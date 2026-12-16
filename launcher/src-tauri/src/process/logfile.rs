//! Keep disk work on the same batch boundary as the UI and crash history.
use super::Line;
use std::{
    fs::{self, File, OpenOptions},
    io::{self, BufWriter, Write},
    path::Path,
};

const ROTATE_BYTES: u64 = 8 * 1024 * 1024;

pub(super) fn open(logs: &Path) -> io::Result<BufWriter<File>> {
    fs::create_dir_all(logs)?;
    let path = logs.join("launcher.log");
    // Rotate only between operations: a crash tail must stay with its context.
    // Never delete the previous log before a successful replacement. On a
    // sharing violation (e.g. a log viewer), keep appending to the current log.
    if fs::symlink_metadata(&path).is_ok_and(|m| m.is_file() && m.len() >= ROTATE_BYTES) {
        let previous = logs.join("launcher.previous.log");
        let replaceable = match fs::symlink_metadata(&previous) {
            Ok(m) => m.is_file() && !m.permissions().readonly(),
            Err(e) => e.kind() == io::ErrorKind::NotFound,
        };
        if replaceable {
            let _ = fs::rename(&path, previous);
        }
    }
    let file = OpenOptions::new().create(true).append(true).open(path)?;
    Ok(BufWriter::new(file))
}

pub(super) fn append(log: &mut BufWriter<impl Write>, lines: &[Line]) -> io::Result<()> {
    for line in lines {
        writeln!(log, "[{}] {}", line.source, line.text)?;
    }
    // Even the last, single-line launcher note is readable before process-log.
    log.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v086_log_batch_is_visible_before_ui() {
        #[derive(Default)]
        struct Sink {
            bytes: Vec<u8>,
            writes: usize,
        }
        impl Write for Sink {
            fn write(&mut self, data: &[u8]) -> io::Result<usize> {
                self.writes += 1;
                self.bytes.write(data)
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let mut writer = BufWriter::with_capacity(8192, Sink::default());
        let lines: Vec<_> = (0..256)
            .map(|n| Line {
                source: if n % 2 == 0 { "stdout" } else { "stderr" },
                text: if n == 0 {
                    String::new()
                } else {
                    format!("雪 {n}")
                },
            })
            .collect();
        let mut expected = String::new();
        for line in &lines {
            expected.push_str(&format!("[{}] {}\n", line.source, line.text));
        }
        append(&mut writer, &lines).unwrap();
        assert_eq!(writer.get_ref().bytes, expected.as_bytes());
        assert_eq!(writer.get_ref().writes, 1);
        for text in ["A".repeat(16 * 1024), "Сбой".into()] {
            expected.push_str(&format!("[launcher] {text}\n"));
            append(
                &mut writer,
                &[Line {
                    source: "launcher",
                    text,
                }],
            )
            .unwrap();
            assert_eq!(writer.get_ref().bytes, expected.as_bytes());
        }
    }

    #[test]
    fn v086_log_rotation_preserves_last_operation() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let current = root.join("launcher.log");
        let previous = root.join("launcher.previous.log");
        File::create(&current)
            .unwrap()
            .set_len(ROTATE_BYTES - 1)
            .unwrap();
        drop(open(root).unwrap());
        assert!(!previous.exists());
        let mut writer = open(root).unwrap();
        writer.write_all(b"last error\n").unwrap();
        writer.flush().unwrap();
        assert!(!previous.exists());
        drop(writer);
        fs::write(&previous, b"old").unwrap();
        drop(open(root).unwrap());
        assert!(fs::read(&previous).unwrap().ends_with(b"last error\n"));
        assert_eq!(fs::metadata(&current).unwrap().len(), 0);

        fs::remove_file(&previous).unwrap();
        fs::create_dir(&previous).unwrap();
        File::create(&current)
            .unwrap()
            .set_len(ROTATE_BYTES)
            .unwrap();
        let mut writer = open(root).unwrap();
        writer.write_all(b"appended").unwrap();
        writer.flush().unwrap();
        assert!(previous.is_dir());
        assert_eq!(fs::metadata(&current).unwrap().len(), ROTATE_BYTES + 8);
    }
}
