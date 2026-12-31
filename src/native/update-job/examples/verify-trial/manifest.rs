use crate::{PUBLISHER, VERSION, check, input};
use rd_update_job::digest_id;
use serde::{Deserialize, de::DeserializeOwned};
use std::{io, path::Path};

/// All paths and digests belong to the same FFmpeg.GPL 20260918.1.0 package
/// used by the desktop decoder. A mutable trial.json cannot choose a codec.
pub const CODECS: [(&str, &str); 5] = [
    (
        "avcodec-63.dll",
        "0910CA1CBB39E56824F03393465F2C7A003E08AB2D973B634A49CD375073E86C",
    ),
    (
        "avutil-61.dll",
        "FB898993A1FFDB21B90E07EACB6884CB992A471FCC644C6C6AD4213154D99123",
    ),
    (
        "swscale-10.dll",
        "8EA5CE6ED03646F1C3EA1B6D99DE999EA377AF989AEA9CC97EAEF3F0A0B12B06",
    ),
    (
        "swresample-7.dll",
        "35366620AC0AADF659909D82ACAA734B568BC0F84DF5D8B6BBFB3496D2470653",
    ),
    (
        "LICENSE.txt",
        "8CEB4B9EE5ADEDDE47B31E975C1D90C73AD27B6B165A1DCD80C7C545EB65B903",
    ),
];

// Typed fields reject duplicate keys, unknown paths and JSON type coercion.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "PascalCase")]
pub struct Payload {
    pub standby: String,
    pub tray: String,
    pub update_job: String,
    pub updater: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Build {
    version: String,
    source_commit: String,
    #[serde(rename = "sourceDirty")]
    _dirty: bool,
    local_trial: bool,
    pub executable_sha256: String,
    pub desktop_sha256: Option<String>,
    updater_sha256: String,
    pub payload_sha256: Payload,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Native {
    computer: String,
    version: String,
    local_trial: bool,
    publisher: String,
    pub paired_sha256: String,
    files: Files,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Files {
    #[serde(rename = "RemoteDebugger.Desktop.exe")]
    desktop: String,
    #[serde(rename = "RemoteDebugger.Notice.dll")]
    notice: String,
    #[serde(rename = "RemoteDebugger.FramePrep.dll")]
    frame_prep: String,
    #[serde(rename = "RemoteDebugger.Tray.exe")]
    tray: String,
    #[serde(rename = r"codecs\avcodec-63.dll")]
    codec: String,
    #[serde(rename = r"codecs\avutil-61.dll")]
    util: String,
    #[serde(rename = r"codecs\swscale-10.dll")]
    scale: String,
    #[serde(rename = r"codecs\swresample-7.dll")]
    resample: String,
    #[serde(rename = r"codecs\LICENSE.txt")]
    license: String,
}

pub fn read<T: DeserializeOwned>(path: &Path) -> io::Result<T> {
    let file = input(path)?;
    check(
        (1..=65536).contains(&file.metadata()?.len()),
        "Invalid trial manifest length",
    )?;
    serde_json::from_reader(file).map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Invalid {}: {e}", path.display()),
        )
    })
}

impl Build {
    pub fn check_revision(&self, signed: Option<&str>) -> io::Result<()> {
        check(
            signed == Some(self.source_commit.as_str()),
            "The trial build revision does not match the signed host",
        )
    }

    pub fn validate(&self) -> io::Result<()> {
        let payload = &self.payload_sha256;
        check(
            self.local_trial
                && self.version == VERSION
                && matches!(self.source_commit.len(), 40 | 64)
                && self.source_commit.bytes().all(|c| c.is_ascii_hexdigit())
                && self.updater_sha256 == payload.updater
                && self.desktop_sha256.as_deref().is_none_or(digest_id)
                && [
                    &self.executable_sha256,
                    &payload.standby,
                    &payload.tray,
                    &payload.updater,
                    &payload.update_job,
                ]
                .into_iter()
                .all(|pin| digest_id(pin)),
            "Expected a complete local 0.12.7 build with matching updater pins",
        )
    }

    pub fn candidate<'a>(&self, native: &'a Native) -> io::Result<(&'a str, &'a str, &'a str)> {
        self.validate()?;
        check(
            native.computer == "PC-PATRICE"
                && native.local_trial
                && native.version == VERSION
                && native.publisher == PUBLISHER
                && digest_id(&native.paired_sha256),
            "The native trial machine, release or publisher is incorrect",
        )?;
        let files = &native.files;
        check(
            self.desktop_sha256.as_ref() == Some(&files.desktop)
                && self.payload_sha256.tray == files.tray
                && digest_id(&files.notice)
                && digest_id(&files.frame_prep),
            "The desktop, tray, support notice or frame preparation pin is incorrect",
        )?;
        for ((name, hash), actual) in CODECS.into_iter().zip([
            &files.codec,
            &files.util,
            &files.scale,
            &files.resample,
            &files.license,
        ]) {
            check(actual == hash, &format!("Unexpected FFmpeg pin for {name}"))?;
        }
        Ok((&files.desktop, &files.notice, &files.frame_prep))
    }
}
