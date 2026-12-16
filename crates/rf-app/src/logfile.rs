//! The log file: what the app logs (warnings and errors unless `RUST_LOG` says otherwise) goes
//! to `rustyfiles.log` in the settings folder as well as to stderr, which a release build has
//! none of. The file is kept small: at 1 MB it becomes `rustyfiles.log.old` (replacing the
//! previous one) and a new file starts.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;

const MAX_BYTES: u64 = 1 << 20;
const NAME: &str = "rustyfiles.log";

/// Where the log is written (None without a settings folder).
pub fn path() -> Option<PathBuf> {
    crate::settings::app_dir().map(|d| d.join(NAME))
}

/// The file whose first line is the log filter when `RUST_LOG` is not set (`rf_app::dock=debug` and the like). WHY A FILE: the shell
/// host is started by the guard, which passes no `RUST_LOG` of ours, so a detailed log of the Windows shell needed a sign-out with the
/// variable set system-wide. `rustyfiles --shell-restart --log=<filter>` writes it and restarts the host; `--log=off` removes it.
const FILTER_FILE: &str = "log-filter.txt";

/// The filter from [`FILTER_FILE`]: its first line that is not empty and not a `#` comment, at most 500 characters.
pub fn filter_override() -> Option<String> {
    let text = std::fs::read_to_string(crate::settings::app_dir()?.join(FILTER_FILE)).ok()?;
    filter_from(&text)
}

fn filter_from(text: &str) -> Option<String> {
    text.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with('#')).filter(|l| l.len() <= 500).map(str::to_string)
}

/// Writes the filter (`off` or an empty one removes the file).
pub fn set_filter_override(filter: &str) -> std::io::Result<()> {
    let dir = crate::settings::app_dir().ok_or_else(|| std::io::Error::other("no settings folder"))?;
    let file = dir.join(FILTER_FILE);
    let filter = filter.trim();
    if filter.is_empty() || filter == "off" {
        return match std::fs::remove_file(&file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    std::fs::write(file, format!("{filter}\n"))
}

/// Writes to stderr and to the log file. Lines are appended whole, so several rustyfiles
/// processes can share the file.
pub struct Tee {
    file: Option<File>,
    path: Option<PathBuf>,
    written: u64,
    /// Also to stderr (off in the test, which writes a megabyte).
    echo: bool,
}

impl Tee {
    pub fn new() -> Tee {
        let path = path();
        let mut t = Tee { file: None, path, written: 0, echo: true };
        t.open();
        t
    }

    fn open(&mut self) {
        let Some(path) = &self.path else { return };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        // a full file is put aside first (also one left full by another process)
        if std::fs::metadata(path).is_ok_and(|m| m.len() >= MAX_BYTES) {
            let old = path.with_extension("log.old");
            let _ = std::fs::remove_file(&old);
            let _ = std::fs::rename(path, &old);
        }
        self.file = OpenOptions::new().create(true).append(true).open(path).ok();
        self.written = self.file.as_ref().and_then(|f| f.metadata().ok()).map_or(0, |m| m.len());
    }
}

impl Default for Tee {
    fn default() -> Self {
        Self::new()
    }
}

impl Write for Tee {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.echo {
            let _ = std::io::stderr().write_all(buf);
        }
        if let Some(f) = &mut self.file {
            if f.write_all(buf).is_ok() {
                self.written += buf.len() as u64;
            }
        }
        if self.written >= MAX_BYTES && buf.ends_with(b"\n") {
            self.file = None;
            self.open();
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        let _ = std::io::stderr().flush();
        if let Some(f) = &mut self.file {
            let _ = f.flush();
        }
        Ok(())
    }
}

/// Registers `builder` as the global logger, filtering out expected Linux startup font probe
/// warnings from `gpui_kit::init` before `settings::apply_component_theme` applies the
/// resolved system fonts.
pub fn init_logger(builder: &mut env_logger::Builder) {
    #[cfg(not(target_os = "linux"))]
    {
        builder.init();
    }
    #[cfg(target_os = "linux")]
    {
        let logger = builder.build();
        let max = logger.filter();
        if log::set_boxed_logger(Box::new(LinuxFilterLogger(logger))).is_ok() {
            log::set_max_level(max);
        }
    }
}

#[cfg(any(target_os = "linux", test))]
fn suppress_linux_startup_font_probe(level: log::Level, target: &str, msg: &str) -> bool {
    if level != log::Level::Warn {
        return false;
    }
    // `gpui-pre-linux` maps `.SystemUIFont` to `"IBM Plex Sans"` and `gpui-base` defaults Linux
    // monospace to `"DejaVu Sans Mono"`; `gpui_kit::init` probes both before our theme sets
    // the distro's actual installed fonts.
    (target == "gpui::text_system" && msg.contains("\".SystemUIFont\""))
        || (target == "gpui_component::theme::mono_font" && msg.contains("DejaVu Sans Mono"))
}

#[cfg(target_os = "linux")]
struct LinuxFilterLogger(env_logger::Logger);

#[cfg(target_os = "linux")]
impl log::Log for LinuxFilterLogger {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        self.0.enabled(metadata)
    }

    fn log(&self, record: &log::Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        if record.level() == log::Level::Warn
            && matches!(record.target(), "gpui::text_system" | "gpui_component::theme::mono_font")
        {
            let msg = record.args().to_string();
            if suppress_linux_startup_font_probe(record.level(), record.target(), &msg) {
                return;
            }
        }
        self.0.log(record);
    }

    fn flush(&self) {
        self.0.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_filter_file_gives_its_first_real_line() {
        assert_eq!(filter_from("# a comment\n\n  warn,rf_app::dock=debug  \nignored\n").as_deref(), Some("warn,rf_app::dock=debug"));
        assert_eq!(filter_from(""), None);
        assert_eq!(filter_from("# only a comment\n"), None);
        assert_eq!(filter_from(&"x".repeat(501)), None, "a runaway file is not a filter");
    }

    /// A full log is put aside as `.old` and a new one starts; lines are never lost in between.
    #[test]
    fn a_full_log_is_put_aside() {
        let dir = std::env::temp_dir().join(format!("rf-log-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(NAME);
        let mut t = Tee { file: None, path: Some(path.clone()), written: 0, echo: false };
        t.open();
        let line = format!("{}\n", "x".repeat(1023));
        for _ in 0..1024 {
            t.write_all(line.as_bytes()).unwrap();
        }
        // exactly 1 MB written: the file was put aside, the next line starts a new one
        t.write_all(b"after\n").unwrap();
        t.flush().unwrap();
        assert_eq!(std::fs::metadata(dir.join("rustyfiles.log.old")).unwrap().len(), MAX_BYTES);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "after\n");
        drop(t);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn suppresses_only_linux_startup_font_probes() {
        assert!(suppress_linux_startup_font_probe(
            log::Level::Warn,
            "gpui::text_system",
            "failed to load font Font { family: \".SystemUIFont\", weight: FontWeight(400.0) }: no font found"
        ));
        assert!(suppress_linux_startup_font_probe(
            log::Level::Warn,
            "gpui_component::theme::mono_font",
            "Monospace font \"DejaVu Sans Mono\" is not installed, using \"Noto Sans Mono\" instead."
        ));

        assert!(!suppress_linux_startup_font_probe(
            log::Level::Warn,
            "gpui::text_system",
            "failed to load font Font { family: \"SomeMissingFont\" }: no font found"
        ));
        assert!(!suppress_linux_startup_font_probe(
            log::Level::Error,
            "gpui::text_system",
            "failed to load font Font { family: \".SystemUIFont\" }"
        ));
        assert!(!suppress_linux_startup_font_probe(
            log::Level::Warn,
            "rf_app::settings",
            "Monospace font \"DejaVu Sans Mono\" is not installed"
        ));
    }
}
