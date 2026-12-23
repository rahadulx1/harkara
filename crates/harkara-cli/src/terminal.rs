//! The live terminal reporter.

use crate::report::{error_message, failed, Report};
use harkara_engine::RunEvent;
use serde_json::Value;

pub struct Terminal {
    pub color: bool,
    pub iterations: usize,
}

impl Terminal {
    fn paint(&self, code: &str, s: &str) -> String {
        if self.color {
            format!("\x1b[{code}m{s}\x1b[0m")
        } else {
            s.to_owned()
        }
    }

    pub fn event(&self, event: &RunEvent) {
        match event {
            RunEvent::Iteration(i) if self.iterations > 1 => {
                println!(
                    "\n{}",
                    self.paint("1", &format!("Iteration {}/{}", i + 1, self.iterations))
                );
            }
            RunEvent::ItemStart { path, .. } => {
                println!(
                    "\n{}",
                    self.paint("1", &path.get(1..).unwrap_or_default().join(" / "))
                );
            }
            RunEvent::Response(r) => {
                for x in &r.exchanges {
                    let line = format!(
                        "{} {} [{} {}, {} ms]",
                        x.method,
                        x.url,
                        x.status,
                        x.reason,
                        x.timing.total.as_millis()
                    );
                    println!("  {}", printable(&line));
                }
            }
            RunEvent::RequestError(m) => println!(
                "  {}",
                self.paint("31", &format!("error: {}", printable(m)))
            ),
            RunEvent::Skipped => println!("  skipped by script"),
            RunEvent::Console { level, args } => println!(
                "  {}",
                self.paint("2", &format!("{level}: {}", console(args)))
            ),
            RunEvent::ScriptError(e) => {
                println!(
                    "  {}",
                    self.paint(
                        "31",
                        &printable(&format!("{} in {}: {}", e.name, e.script, e.message))
                    )
                );
            }
            RunEvent::Assertion(a) if a.skipped => println!("  - {} (skipped)", printable(&a.name)),
            RunEvent::Assertion(a) if failed(a) => {
                println!(
                    "  {}",
                    self.paint(
                        "31",
                        &printable(&format!("✗ {}: {}", a.name, error_message(a)))
                    )
                );
            }
            RunEvent::Assertion(a) => {
                println!("  {} {}", self.paint("32", "✓"), printable(&a.name))
            }
            RunEvent::Iteration(_) | RunEvent::ItemDone(_) => {}
        }
    }

    pub fn summary(&self, report: &Report) {
        let stats = report.stats();
        println!();
        for (label, key) in [
            ("iterations", "iterations"),
            ("requests", "requests"),
            ("tests", "assertions"),
        ] {
            println!(
                "{label:<12}{:>6} total {:>6} failed",
                stats[key]["total"], stats[key]["failed"]
            );
        }
        println!("{:<12}{:>6} ms", "duration", report.elapsed.as_millis());
        let failures = report.failures();
        if !failures.is_empty() {
            println!(
                "\n{}",
                self.paint("31", &format!("{} failed", failures.len()))
            );
        }
        for (i, f) in failures.iter().enumerate() {
            let text = format!(
                "{}. {} \"{}\" in {} (iteration {})",
                i + 1,
                f.kind,
                f.name,
                f.source,
                f.iteration + 1
            );
            println!("{}\n   {}", printable(&text), printable(&f.message));
        }
    }
}

pub fn console(args: &[Value]) -> String {
    let text = |v: &Value| v.as_str().map_or_else(|| v.to_string(), str::to_owned);
    printable(&args.iter().map(text).collect::<Vec<_>>().join(" "))
}

/// Servers and scripts control this text, so terminal escape codes must not get through.
pub fn printable(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_control() && !matches!(c, '\n' | '\t') {
                '\u{fffd}'
            } else {
                c
            }
        })
        .collect()
}
