//! Add Application owns the reviewed file, including its temporary directory.
//! Only the explicit Add action can start an upload.
use super::{Entry, Model, Worker, catalog};
use crate::catalog_sources::{self, Candidate};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    io,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicI32, Ordering},
    },
};

#[derive(Deserialize, Serialize)]
#[serde(rename_all(serialize = "PascalCase"))]
struct Row {
    name: String,
    id: String,
    version: String,
}

enum Outcome {
    Search(io::Result<Vec<Row>>),
    Review(io::Result<Arc<Candidate>>),
    Upload(io::Result<Box<Entry>>),
}

pub(super) enum Reply {
    Continue(Option<Value>),
    Added(Box<Entry>),
}

#[derive(Default)]
pub(super) struct Picker {
    browse: bool,
    rows: Vec<Row>,
    selected: Option<usize>,
    candidate: Option<Arc<Candidate>>,
    worker: Option<Worker<Outcome>>,
    progress: Arc<AtomicI32>,
    status: String,
    error: Option<String>,
}

impl Picker {
    pub(super) fn new(browse: bool) -> Self {
        Self {
            browse,
            ..Self::default()
        }
    }

    pub(super) fn display(&self, m: &Model) -> Value {
        let t = |key| m.text(key);
        let busy = self.worker.is_some();
        let review = self.candidate.is_some();
        let details = self.candidate.as_ref().map(|candidate| {
            let e = &candidate.entry;
            let (source, tip) = if e.source == "winget" {
                ("WinGet", e.winget_id.as_str())
            } else {
                (t("MaintFile"), candidate.file.file_name().and_then(|n| n.to_str()).unwrap_or_default())
            };
            let installer = match e.kind.as_str() {
                "inno" => "Inno Setup", "msi" => "Windows Installer (MSI)",
                "msix" => "MSIX", "nsis" => "NSIS", _ => "—",
            };
            json!({
                "Title":e.name, "Labels":[t("MaintAppVersion"),t("MaintPublisher"),t("MaintSource"),t("MaintInstaller")],
                "Values":[e.version,e.publisher,source,installer], "Verified":t("MaintVerified"),
                "TitleTip":format!("{}\r\n{}",e.name,e.sha256),
                "PublisherTip":format!("{}\r\n{}",e.publisher,e.publisher_sha256), "SourceTip":tip
            })
        });
        json!({
            "Title":t("MaintAddTitle"), "Target":t("MaintCatalog"), "Close":t("Close"),
            "First":t("MaintSearch"), "Second":t("MaintBrowse"),
            "Heading":"", "Identity":"", "Caption":"", "VersionLabel":"", "Version":"",
            "Hint":t(if review {"MaintReviewHint"} else {"MaintPerUser"}),
            "Action":t(if review {"MaintAdd"} else {"MaintReview"}),
            "Status":self.status, "Detail":self.error.as_ref().unwrap_or(&self.status),
            "Options":[], "Selected":0, "Debugger":self.browse, "Busy":busy, "CanChoose":!busy,
            "CanSubmit":!busy && (review || self.selected.is_some()), "Failed":self.error.is_some(),
            "Done":false, "Dark":false, "HighContrast":false,
            "Add":{"Placeholder":t("MaintSearchHint"), "Secondary":t(if review {"MaintBack"} else {"Cancel"}),
                "Rows":self.rows, "Index":self.selected.map_or(-1, |i| i as i32), "Review":details}
        })
    }

    fn fail(&mut self, message: &str, error: io::Error) {
        self.status = message.into();
        self.error = Some(error.to_string());
    }

    fn tick(&mut self, m: &Model) -> io::Result<Reply> {
        if !self.worker.as_ref().is_some_and(|w| w.task.is_finished()) {
            if self.worker.is_some() && self.candidate.is_some() {
                let percent = self.progress.load(Ordering::Acquire);
                let text = m
                    .text("MaintUploading")
                    .replace("{0}", &percent.to_string());
                if self.status != text {
                    self.status = text;
                    return Ok(Reply::Continue(Some(json!({"view":self.display(m)}))));
                }
            }
            return Ok(Reply::Continue(None));
        }
        let worker = self.worker.take().ok_or(io::ErrorKind::InvalidData)?;
        let result = worker.task.join().map_err(|_| io::ErrorKind::Other)?;
        self.browse = false;
        self.status.clear();
        let focus = matches!(result, Outcome::Search(_));
        match result {
            Outcome::Search(Ok(rows)) => {
                if rows.is_empty() {
                    self.status = m.text("MaintNoResults").into();
                } else {
                    self.selected = Some(0);
                }
                self.rows = rows;
            }
            Outcome::Search(Err(e)) => self.fail(m.text("MaintUnavailable"), e),
            Outcome::Review(Ok(candidate)) => self.candidate = Some(candidate),
            Outcome::Review(Err(e)) => self.fail(m.text("MaintRejected"), e),
            Outcome::Upload(Ok(entry)) => return Ok(Reply::Added(entry)),
            Outcome::Upload(Err(e)) => self.fail(m.text("MaintFailed"), e),
        }
        Ok(Reply::Continue(Some(
            json!({"view":self.display(m),"focus":focus}),
        )))
    }

    pub(super) fn step(
        &mut self,
        action: u64,
        input: &[u8],
        m: &Model,
        root: &Path,
    ) -> io::Result<Reply> {
        let invalid = io::ErrorKind::InvalidInput;
        if action == 1 {
            return self.tick(m);
        }
        if self.worker.is_some() {
            return Ok(Reply::Continue(None));
        }
        let text = || std::str::from_utf8(input).map_err(|_| invalid);
        let mut focus = false;
        if let Some(candidate) = &self.candidate {
            match action {
                9 => {
                    self.candidate = None;
                    self.status.clear();
                    self.error = None;
                    focus = true;
                }
                6 => {
                    let candidate = candidate.clone();
                    let root = root.to_owned();
                    let progress = self.progress.clone();
                    progress.store(0, Ordering::Release);
                    self.error = None;
                    self.status = m.text("MaintUploading").replace("{0}", "0");
                    self.worker = Some(Worker::spawn(move |cancel| {
                        let upload = || {
                            let client = catalog::online(catalog::authorize(&root)?)?;
                            client
                                .catalog_add(
                                    &candidate.file,
                                    candidate.entry.clone(),
                                    cancel,
                                    &|p| progress.store(p, Ordering::Release),
                                )
                                .map(Box::new)
                        };
                        Outcome::Upload(upload())
                    })?);
                }
                _ => return Ok(Reply::Continue(None)),
            }
        } else {
            match action {
                12 if !self.browse => focus = true,
                3 => focus = true,
                4 | 12 => {
                    self.browse = true;
                    return Ok(Reply::Continue(Some(
                        json!({"view":self.display(m),"pick":m.text("MaintInstaller")}),
                    )));
                }
                13 if self.browse => {
                    let path = text()?.to_owned();
                    if path.is_empty() {
                        self.browse = false;
                        focus = true;
                    } else {
                        self.error = None;
                        self.status = m.text("MaintChecking").into();
                        self.worker = Some(Worker::spawn(move |_| {
                            Outcome::Review(Candidate::local(path).map(Arc::new))
                        })?);
                    }
                }
                7 | 8 => {
                    let query = text()?.trim();
                    if action == 7 && !(2..=100).contains(&query.encode_utf16().count()) {
                        return Ok(Reply::Continue(None));
                    }
                    self.rows.clear();
                    self.selected = None;
                    self.status.clear();
                    self.error = None;
                    if action == 7 {
                        self.status = m.text("MaintSearching").into();
                        let query = query.to_owned();
                        self.worker = Some(Worker::spawn(move |cancel| {
                            Outcome::Search(catalog_sources::search(&query, cancel).and_then(
                                |rows| {
                                    rows.into_iter()
                                        .map(|row| Ok(serde_json::from_value(row)?))
                                        .collect()
                                },
                            ))
                        })?);
                    }
                }
                _ if action == 6 || matches!(action as u32, 5 | 10) => {
                    if action != 6 {
                        let index = (action >> 32) as usize;
                        self.rows.get(index).ok_or(invalid)?;
                        self.selected = Some(index);
                    }
                    if action as u32 != 5 {
                        let row = self
                            .rows
                            .get(self.selected.ok_or(invalid)?)
                            .ok_or(invalid)?;
                        let (id, version) = (row.id.clone(), row.version.clone());
                        self.error = None;
                        self.status = m.text("MaintChecking").into();
                        self.worker = Some(Worker::spawn(move |cancel| {
                            Outcome::Review(Candidate::winget(&id, &version, cancel).map(Arc::new))
                        })?);
                    }
                }
                _ => return Err(invalid.into()),
            }
        }
        Ok(Reply::Continue(Some(
            json!({"view":self.display(m),"focus":focus}),
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelled_browse_preserves_selection_but_editing_invalidates_it() {
        let m = Model::default();
        let root = std::env::temp_dir();
        let mut picker = Picker::new(false);
        picker.rows.push(
            serde_json::from_value(json!({
                "name":"Éditeur", "id":"Example.Editor", "version":"2.1"
            }))
            .unwrap(),
        );
        picker.step(5, &[], &m, &root).unwrap();
        picker.step(4, &[], &m, &root).unwrap();
        picker.step(13, &[], &m, &root).unwrap();
        let view = picker.display(&m);
        assert_eq!(view["Add"]["Rows"][0]["Id"], "Example.Editor");
        assert_eq!(view["CanSubmit"], true);
        picker.step(8, &[], &m, &root).unwrap();
        assert_eq!(picker.display(&m)["CanSubmit"], false);
        assert!(picker.step(6, &[], &m, &root).is_err());
        assert!(picker.step(10, &[], &m, &root).is_err());
        assert!(picker.worker.is_none());
    }
}
