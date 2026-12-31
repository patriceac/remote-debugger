use crate::storage::Paths;
use std::{
    fs,
    path::{Path, PathBuf},
};

pub(crate) struct Fixture {
    root: PathBuf,
    pub paths: Paths,
}
impl Fixture {
    pub fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let root = std::env::current_exe()
            .unwrap()
            .parent()
            .unwrap()
            .join(format!("update-job-test-{}-{id}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let paths = Paths::new(root.join("Program"), root.join("Data"));
        for dir in [&paths.data, &paths.support, &paths.state] {
            fs::create_dir_all(dir).unwrap();
        }
        Self { root, paths }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        if self.root.parent()
            == std::env::current_exe()
                .ok()
                .as_deref()
                .and_then(Path::parent)
            && self
                .root
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("update-job-test-")
        {
            let _ = fs::remove_dir_all(&self.root);
        }
    }
}
