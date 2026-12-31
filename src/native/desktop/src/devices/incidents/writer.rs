//! One ordered writer per log. A repeated incident replaces its own report
//! while every observation remains in the UTC day's events file.
use super::{Date, File, OffsetDateTime, Path, PathBuf, Value, folder, io, prune};
use std::{io::Write, os::windows::fs::OpenOptionsExt, sync::mpsc, thread};
use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

struct Entry {
    now: OffsetDateTime,
    event: Value,
    report: Option<(String, Value)>,
}

pub(super) struct Writer {
    root: PathBuf,
    queue: mpsc::SyncSender<Entry>,
    worker: thread::JoinHandle<()>,
}

impl Writer {
    pub fn start(root: &Path) -> io::Result<Self> {
        let (queue, events) = mpsc::sync_channel::<Entry>(64);
        let home = root.to_path_buf();
        let worker = thread::Builder::new()
            .name("RD local reports".into())
            .spawn(move || {
                let id = uuid::Uuid::new_v4().simple();
                let mut journal: Option<(Date, File)> = None;
                for entry in events {
                    let Ok(_held) = folder(&home, true) else {
                        continue;
                    };
                    let dir = home.join("support-reports");
                    let day = entry.now.date();
                    if journal.as_ref().is_none_or(|(date, _)| *date != day) {
                        let name =
                            format!("{}-events-{id}.jsonl", day.to_string().replace('-', ""));
                        journal = File::options()
                            .write(true)
                            .create_new(true)
                            .share_mode(FILE_SHARE_READ)
                            .open(dir.join(name))
                            .ok()
                            .map(|file| (day, file));
                    }
                    let _ = prune(&home, entry.now);
                    if let Some((_, file)) = &mut journal
                        && let Ok(mut line) = serde_json::to_vec(&entry.event)
                    {
                        line.push(b'\n');
                        let _ = file.write_all(&line);
                    }
                    if let Some((name, report)) = entry.report
                        && let Ok(bytes) = serde_json::to_vec(&report)
                        && bytes.len() <= 8 * 1024 * 1024
                    {
                        let path = dir.join(name);
                        if rd_update_job::durable::safe(&path).is_ok() {
                            let _ = crate::preferences::write_file(path, &bytes);
                        }
                    }
                }
            })?;
        Ok(Self {
            root: root.into(),
            queue,
            worker,
        })
    }

    pub fn push(
        &self,
        root: &Path,
        now: OffsetDateTime,
        event: Value,
        report: Option<(String, Value)>,
    ) {
        if self.root == root {
            let _ = self.queue.send(Entry { now, event, report });
        }
    }

    pub fn finish(self) {
        drop(self.queue);
        let _ = self.worker.join();
    }
}
