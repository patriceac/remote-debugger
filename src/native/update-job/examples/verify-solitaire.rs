//! Offline staging uses the same catalog and image checks as the installed job.
use base64::{Engine, engine::general_purpose::STANDARD};
use rd_update_job::{
    digest, pin_file,
    user_package::{PUBLISHER, UserPackage},
    verify_pinned,
};
use std::{env, io, path::Path};

fn main() -> io::Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    match args.as_slice() {
        [op, data] if op == "catalog" => {
            let encoded = data
                .to_str()
                .filter(|s| s.len() <= 21848)
                .ok_or(io::ErrorKind::InvalidInput)?;
            let bytes = STANDARD
                .decode(encoded)
                .map_err(|_| io::ErrorKind::InvalidData)?;
            println!(
                "{}",
                serde_json::to_string(&UserPackage::parse(&bytes, None)?)?
            );
        }
        [op, file, hash] if op == "image" => {
            let path = Path::new(file);
            let image = pin_file(path)?;
            if hash.to_str() != Some(&digest(&image)?) {
                return Err(io::ErrorKind::InvalidData.into());
            }
            verify_pinned(path, PUBLISHER)?;
        }
        _ => return Err(io::ErrorKind::InvalidInput.into()),
    }
    Ok(())
}
