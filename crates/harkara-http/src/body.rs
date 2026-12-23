use crate::{sse, Error, EventSink, Exchange};
use memmap2::Mmap;
use std::io::{self, Write};
use std::ops::Deref;
use tempfile::NamedTempFile;

/// Bodies above this size live in a temporary file.
const MEMORY_LIMIT: usize = 8 * 1024 * 1024;

/// A decoded response body. Dereferences to its bytes.
#[derive(Debug)]
pub struct Body(Store);

#[derive(Debug)]
enum Store {
    Memory(Vec<u8>),
    Disk { map: Mmap, _file: NamedTempFile },
}

impl Body {
    pub fn is_on_disk(&self) -> bool {
        matches!(self.0, Store::Disk { .. })
    }
}

impl From<Vec<u8>> for Body {
    fn from(bytes: Vec<u8>) -> Self {
        Self(Store::Memory(bytes))
    }
}

impl Deref for Body {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match &self.0 {
            Store::Memory(v) => v,
            Store::Disk { map, .. } => map,
        }
    }
}

/// Collects bytes in memory, then on disk once there are too many.
#[derive(Default)]
pub(crate) struct Spool {
    memory: Vec<u8>,
    file: Option<NamedTempFile>,
    events: Option<sse::Parser>,
}

impl Write for Spool {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if let Some(e) = &mut self.events {
            e.push(data);
        }
        if self.file.is_none() && self.memory.len() + data.len() > MEMORY_LIMIT {
            let mut file = NamedTempFile::new()?;
            file.write_all(&std::mem::take(&mut self.memory))?;
            self.file = Some(file);
        }
        match &mut self.file {
            Some(f) => f.write_all(data)?,
            None => self.memory.extend_from_slice(data),
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Spool {
    fn finish(self) -> io::Result<Body> {
        let Some(file) = self.file else {
            return Ok(self.memory.into());
        };
        // SAFETY: the file is private to this process and lives as long as the map. Another
        // process truncating our temp file is outside what we guard against.
        let map = unsafe { Mmap::map(file.as_file())? };
        Ok(Body(Store::Disk { map, _file: file }))
    }
}

/// Decompresses a body while it arrives.
pub(crate) enum Decoder {
    Plain(Spool),
    Gzip(Box<flate2::write::MultiGzDecoder<Spool>>),
    /// `deflate` may be zlib or raw. The first byte tells which.
    DeflateUnknown,
    Zlib(flate2::write::ZlibDecoder<Spool>),
    Deflate(flate2::write::DeflateDecoder<Spool>),
    Brotli(Box<brotli::DecompressorWriter<Spool>>),
    Zstd(Box<zstd::stream::write::Decoder<'static, Spool>>),
}

impl Decoder {
    /// `events` hears about the events in the body, if it has any.
    pub fn new(exchange: &Exchange, events: Option<&EventSink>) -> Result<Self, Error> {
        let encoding = exchange.header("content-encoding");
        let kind = exchange.header("content-type").unwrap_or_default();
        let kind = kind.split(';').next().unwrap_or_default().trim();
        let spool = Spool {
            events: events
                .filter(|_| kind.eq_ignore_ascii_case("text/event-stream"))
                .map(|e| sse::Parser::new(e.clone())),
            ..Spool::default()
        };
        Ok(
            match encoding
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase()
                .as_str()
            {
                "gzip" | "x-gzip" => {
                    Self::Gzip(Box::new(flate2::write::MultiGzDecoder::new(spool)))
                }
                "deflate" => Self::DeflateUnknown,
                "br" => Self::Brotli(Box::new(brotli::DecompressorWriter::new(spool, 4096))),
                "zstd" => Self::Zstd(Box::new(zstd::stream::write::Decoder::new(spool)?)),
                _ => Self::Plain(spool),
            },
        )
    }

    pub fn push(&mut self, data: &[u8]) -> Result<(), Error> {
        if data.is_empty() {
            return Ok(());
        }
        if let Self::DeflateUnknown = self {
            *self = if data[0] & 0x0f == 8 {
                Self::Zlib(flate2::write::ZlibDecoder::new(Spool::default()))
            } else {
                Self::Deflate(flate2::write::DeflateDecoder::new(Spool::default()))
            };
        }
        match self {
            Self::Plain(w) => w.write_all(data).map_err(Error::Io),
            Self::Gzip(w) => w.write_all(data).map_err(Error::Decode),
            Self::Zlib(w) => w.write_all(data).map_err(Error::Decode),
            Self::Deflate(w) => w.write_all(data).map_err(Error::Decode),
            Self::Brotli(w) => w.write_all(data).map_err(Error::Decode),
            Self::Zstd(w) => w.write_all(data).map_err(Error::Decode),
            Self::DeflateUnknown => unreachable!("replaced above"),
        }
    }

    /// `received` is false for an empty body, which is valid with any encoding.
    pub fn finish(self, received: bool) -> Result<Body, Error> {
        if !received {
            return Ok(vec![].into());
        }
        let spool = match self {
            Self::Plain(w) => w,
            Self::Gzip(w) => w.finish().map_err(Error::Decode)?,
            Self::Zlib(w) => w.finish().map_err(Error::Decode)?,
            Self::Deflate(w) => w.finish().map_err(Error::Decode)?,
            Self::Brotli(w) => w.into_inner().map_err(|_| {
                Error::Decode(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "brotli data ended early",
                ))
            })?,
            Self::Zstd(mut w) => {
                w.flush().map_err(Error::Decode)?;
                w.into_inner()
            }
            Self::DeflateUnknown => Spool::default(),
        };
        Ok(spool.finish()?)
    }
}
