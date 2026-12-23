use crate::{Payload, Segment};
use rand::RngExt;
use std::{io, path::Path};

/// Builds a `multipart/form-data` body with the framing Postman uses.
pub struct Multipart {
    boundary: String,
    segments: Vec<Segment>,
    text: Vec<u8>,
}

impl Default for Multipart {
    fn default() -> Self {
        let mut rng = rand::rng();
        let digits: String = (0..24)
            .map(|_| char::from(b'0' + rng.random_range(0..10u8)))
            .collect();
        Self::with_boundary(&format!("--------------------------{digits}"))
    }
}

impl Multipart {
    pub fn with_boundary(boundary: &str) -> Self {
        Self {
            boundary: boundary.into(),
            segments: vec![],
            text: vec![],
        }
    }

    pub fn boundary(&self) -> &str {
        &self.boundary
    }

    fn header(&mut self, name: &str, file_name: Option<&str>, content_type: Option<&str>) {
        let mut h = format!(
            "--{}\r\nContent-Disposition: form-data; name=\"{name}\"",
            self.boundary
        );
        if let Some(f) = file_name {
            h.push_str(&format!("; filename=\"{f}\""));
            if !f.is_ascii() {
                let encoded = harkara_model::url::encode(f, harkara_model::url::Set::UserInfo);
                h.push_str(&format!("; filename*=UTF-8''{encoded}"));
            }
        }
        if let Some(c) = content_type {
            h.push_str(&format!("\r\nContent-Type: {c}"));
        }
        h.push_str("\r\n\r\n");
        self.text.extend(h.bytes());
    }

    pub fn text(&mut self, name: &str, value: &str, content_type: Option<&str>) {
        self.header(name, None, content_type);
        self.text.extend(value.bytes());
        self.text.extend(b"\r\n");
    }

    /// A file field without a chosen file, as browsers send it.
    pub fn empty_file(&mut self, name: &str) {
        self.header(name, Some(""), None);
        self.text.extend(b"\r\n");
    }

    pub fn file(
        &mut self,
        name: &str,
        path: &Path,
        file_name: Option<&str>,
        content_type: Option<&str>,
    ) -> io::Result<()> {
        let len = std::fs::metadata(path)?.len();
        let own_name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let guessed = mime_guess::from_path(path)
            .first_or_octet_stream()
            .to_string();
        self.header(
            name,
            Some(file_name.unwrap_or(&own_name)),
            Some(content_type.unwrap_or(&guessed)),
        );
        self.segments
            .push(Segment::Bytes(std::mem::take(&mut self.text)));
        self.segments.push(Segment::File {
            path: path.into(),
            len,
        });
        self.text.extend(b"\r\n");
        Ok(())
    }

    pub fn finish(mut self) -> Payload {
        self.text
            .extend(format!("--{}--\r\n", self.boundary).bytes());
        self.segments.push(Segment::Bytes(self.text));
        Payload::Segments(self.segments)
    }
}
