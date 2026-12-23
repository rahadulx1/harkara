//! Notes about crashes, which stay on this computer until the user passes them on.

use std::{
    backtrace::Backtrace,
    fmt::Write,
    panic::PanicHookInfo,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

/// Older notes are deleted.
const KEEP: usize = 5;

/// Writes a note into `folder` whenever something panics. What the user worked on is left out:
/// the message of a panic may contain it, so only the place in the code is kept.
pub fn install(folder: PathBuf) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = write(&folder, info);
        previous(info);
    }));
}

fn write(folder: &Path, info: &PanicHookInfo) -> std::io::Result<()> {
    let place = info
        .location()
        .map(|l| format!("{}:{}", l.file(), l.line()));
    let mut text = format!(
        "Harkara {} on {} {}\nCrashed at {}\n",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        place.as_deref().unwrap_or("an unknown place"),
    );
    // The path of the home folder has the name of the user.
    let trace = Backtrace::force_capture().to_string();
    let home = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE"));
    let trace = match home {
        Ok(home) if home.len() > 1 => trace.replace(&home, "~"),
        _ => trace,
    };
    let _ = write!(text, "\n{trace}");
    std::fs::create_dir_all(folder)?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let name = format!("crash-{}.txt", now.unwrap_or_default().as_millis());
    std::fs::write(folder.join(name), text)?;
    let mut notes: Vec<_> = std::fs::read_dir(folder)?
        .filter_map(|e| Some(e.ok()?.path()))
        .filter(|p| {
            let name = p.file_name().unwrap_or_default().to_string_lossy();
            name.starts_with("crash-") && name.ends_with(".txt")
        })
        .collect();
    notes.sort();
    for old in notes.iter().rev().skip(KEEP) {
        std::fs::remove_file(old)?;
    }
    Ok(())
}
