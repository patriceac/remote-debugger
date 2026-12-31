//! Only the enrolled updater may answer. The pinned Windows service supplies
//! a second one-use challenge, independent of the receiving desktop.
use crate::cli_platform::update_check_pipe;
use rd_controller::wire;
use serde::Deserialize;
use serde_json::{Value, json};
use std::io;
use tokio::io::{AsyncRead, AsyncWrite};

fn check_response(body: &[u8], nonce: &str) -> io::Result<()> {
    #[derive(Deserialize)]
    struct Response {
        // The host deserializes case-insensitively. Reject duplicate spellings.
        #[serde(alias = "Id", alias = "ID", alias = "iD")]
        id: String,
    }
    let response: Response = serde_json::from_slice(body)?;
    (response.id == nonce)
        .then_some(())
        .ok_or_else(|| io::ErrorKind::InvalidData.into())
}

pub(crate) async fn check<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    id: &str,
    binary: &str,
    current: impl Fn() -> bool,
) -> io::Result<Value> {
    let mut pipe = update_check_pipe().await?;
    let nonce = wire::read(&mut pipe).await?;
    let nonce = nonce
        .as_str()
        .filter(|v| rd_update_job::digest_id(v))
        .ok_or(io::ErrorKind::InvalidData)?;
    if !current() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    wire::send(
        stream,
        &json!({"id":id,"ok":true,"data":{"checkNonce":nonce}}),
    )
    .await?;
    let signed = wire::read(stream).await?;
    let proof = signed
        .as_str()
        .filter(|p| p.len() == 88)
        .ok_or(io::ErrorKind::InvalidData)?;
    if !current() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    wire::send(&mut pipe, &json!({"proof":proof,"binary":binary})).await?;
    let response = wire::bytes(&mut pipe).await?;
    check_response(&response, nonce)?;
    let result = wire::require(serde_json::from_slice(&response)?)?;
    if result["requested"] != true {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(json!({"requested":true}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn response_must_identify_the_exact_challenge_once() {
        let nonce = "A".repeat(64);
        let body = format!(r#"{{"id":"{nonce}","ok":true}}"#);
        assert!(check_response(body.as_bytes(), &nonce).is_ok());
        assert!(check_response(body.as_bytes(), &nonce.to_lowercase()).is_err());
        let duplicate = format!(r#"{{"id":"{nonce}","Id":"other"}}"#);
        assert!(check_response(duplicate.as_bytes(), &nonce).is_err());
    }
}
