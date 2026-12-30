//! Interoperate with the managed receiver's Bouncy Castle PairingExchange.
//! Use the standard J-PAKE participant for all rounds and key confirmation.
//! This layer only converts wire representations and binds the transcript to
//! the already-pinned TLS certificate and the true running controller image.
use super::{denied, invalid, is_hex, wire};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::Sha256;
use std::io;
use tc_bigint::{ArrayEncoding, PaddedBigUint as Number};
use tc_jpake::{
    JPakeParams, JPakeParticipant, JPakeRound1Payload, JPakeRound2Payload, JPakeRound3Payload,
    JPakeZeroKnowledgeProof as Proof,
};
use tokio::io::{AsyncRead, AsyncWrite};
use zeroize::Zeroizing;

const PROTOCOL: &str = "RemoteDebugger.Pair.JPAKE.v2";

fn unsigned(bytes: &[u8]) -> String {
    let encoded = hex::encode(bytes);
    let digits = encoded.trim_start_matches('0');
    if digits.is_empty() {
        "0".into()
    } else {
        digits.into()
    }
}

fn encode(n: &Number) -> String {
    unsigned(&ArrayEncoding::<u8>::to_be(n))
}

fn decode(text: &str) -> io::Result<Vec<u8>> {
    if text.is_empty() || text.len() > 800 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid("Invalid pairing value."));
    }
    let bytes = if text.len() % 2 == 1 {
        hex::decode(format!("0{text}"))
    } else {
        hex::decode(text)
    };
    bytes.map_err(|_| invalid("Invalid pairing value."))
}

fn number(text: &str) -> io::Result<Number> {
    let Ok(value) = Number::from_be(&decode(text)?);
    Ok(value)
}

// Bouncy Castle transports the MAC as a signed hexadecimal BigInteger.
// tc_jpake transports the same full 32 bytes. Preserve leading zeros on input.
fn negate(value: &mut [u8]) {
    let mut carry = 1u8;
    for byte in value.iter_mut().rev() {
        let (next, overflow) = (!*byte).overflowing_add(carry);
        *byte = next;
        carry = overflow as u8;
    }
}

fn encode_tag(tag: &[u8]) -> String {
    if tag[0] < 128 {
        return unsigned(tag);
    }
    let mut magnitude = tag.to_vec();
    negate(&mut magnitude);
    format!("-{}", unsigned(&magnitude))
}

fn decode_tag(text: &str) -> io::Result<Vec<u8>> {
    let negative = text.starts_with('-');
    let bytes = decode(text.strip_prefix('-').unwrap_or(text))?;
    if bytes.len() > 32 {
        return Err(invalid("Invalid pairing tag."));
    }
    let mut tag = vec![0u8; 32];
    tag[32 - bytes.len()..].copy_from_slice(&bytes);
    if negative {
        negate(&mut tag);
    }
    if (tag[0] >= 128) != negative {
        return Err(invalid("Invalid signed pairing tag."));
    }
    Ok(tag)
}

#[derive(Deserialize)]
struct Message {
    #[serde(rename = "participantId")]
    sender: String,
    values: Vec<String>,
}

impl Message {
    fn parse(value: Value, count: usize, expected: Option<&str>) -> io::Result<Self> {
        let msg = serde_json::from_value::<Message>(value)
            .map_err(|_| invalid("Invalid pairing payload."))?;
        if msg.values.len() != count
            || msg
                .sender
                .strip_prefix("agent-")
                .is_none_or(|id| !is_hex(id, 32))
            || expected.is_some_and(|id| id != msg.sender)
        {
            return Err(invalid("Invalid pairing participant or round."));
        }
        Ok(msg)
    }

    fn proof(&self, index: usize) -> io::Result<Proof> {
        Ok(Proof::new(
            number(&self.values[index])?,
            number(&self.values[index + 1])?,
        ))
    }
}

pub(super) async fn pair<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    ticket: &str,
    fingerprint: &str,
    binary: &str,
    machine: &str,
) -> io::Result<Zeroizing<String>> {
    if ![ticket, fingerprint, binary]
        .into_iter()
        .all(|s| is_hex(s, 64))
    {
        return Err(denied());
    }
    let id = format!("controller-{}", uuid::Uuid::new_v4().simple());
    let mut participant = JPakeParticipant::new(rand::make_rng::<rand::rngs::StdRng>());
    participant
        .init(&JPakeParams::new(&id, ticket.as_bytes()))
        .map_err(|_| denied())?;
    let first = participant
        .create_round1_payload_to_send()
        .map_err(|_| denied())?;
    let a = first.knowledge_proof_for_x1();
    let b = first.knowledge_proof_for_x2();
    let round = json!({"participantId": id, "values":[
        encode(first.gx1()), encode(first.gx2()), encode(a.gv()), encode(a.r()), encode(b.gv()), encode(b.r())
    ]});
    let request = wire::Request::new(
        "pair.v2",
        "",
        binary,
        json!({
            "protocol":PROTOCOL,"binarySha256":binary,"controllerName":machine,"ticket":ticket,"round":round
        }),
        60,
    );
    wire::send(stream, &request).await?;
    let first = Message::parse(wire::reply(stream, &request.id).await?, 6, None)?;
    participant
        .validate_round1_payload_received(&JPakeRound1Payload::new(
            &first.sender,
            number(&first.values[0])?,
            number(&first.values[1])?,
            first.proof(2)?,
            first.proof(4)?,
        ))
        .map_err(|_| denied())?;

    let second = participant
        .create_round2_payload_to_send()
        .map_err(|_| denied())?;
    let proof = second.knowledge_proof_for_x2s();
    wire::send(stream, &json!({"participantId":id,"values":[encode(second.a()),encode(proof.gv()),encode(proof.r())]})).await?;
    let second = Message::parse(wire::read(stream).await?, 3, Some(&first.sender))?;
    participant
        .validate_round2_payload_received(&JPakeRound2Payload::new(
            &second.sender,
            number(&second.values[0])?,
            second.proof(1)?,
        ))
        .map_err(|_| denied())?;

    let keying = participant
        .calculate_keying_material()
        .map_err(|_| denied())?;
    let third = participant
        .create_round3_payload_to_send(&keying)
        .map_err(|_| denied())?;
    wire::send(
        stream,
        &json!({"participantId":id,"values":[encode_tag(third.mac_tag())]}),
    )
    .await?;
    let third = Message::parse(wire::read(stream).await?, 1, Some(&first.sender))?;
    participant
        .validate_round3_payload_received(
            &JPakeRound3Payload::new(&third.sender, decode_tag(&third.values[0])?),
            &keying,
        )
        .map_err(|_| denied())?;

    let raw = Zeroizing::new(ArrayEncoding::<u8>::to_be(&*keying));
    let offset = raw.iter().position(|v| *v != 0).ok_or_else(denied)?;
    let mut key = Zeroizing::new([0u8; 32]);
    Hkdf::<Sha256>::new(None, &raw[offset..])
        .expand(
            format!("{PROTOCOL}|{fingerprint}|{binary}").as_bytes(),
            &mut *key,
        )
        .map_err(|_| denied())?;
    let mac = |role: &str, token: &str| {
        let mut hmac =
            Hmac::<Sha256>::new_from_slice(&*key).expect("SHA256 HMAC supports 32-byte keys");
        hmac.update(format!("{PROTOCOL}|{role}|{fingerprint}|{binary}|").as_bytes());
        hmac.update(token.as_bytes());
        hmac
    };
    let proof = hex::encode_upper(mac("controller", "").finalize().into_bytes());
    wire::send(stream, &json!({"proof":proof})).await?;
    let mut grant = wire::reply(stream, &request.id).await?;
    let Value::String(token) = grant["token"].take() else {
        return Err(denied());
    };
    let token = Zeroizing::new(token);
    let proof = grant["proof"].as_str().ok_or_else(denied)?;
    if !is_hex(&token, 64) || !is_hex(proof, 64) {
        return Err(denied());
    }
    mac("agent", &token)
        .verify_slice(&hex::decode(proof).map_err(|_| denied())?)
        .map_err(|_| denied())?;
    Ok(token)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    #[ignore = "requires the original Windows Core release build as a reference"]
    async fn pair_with_managed_receiver() {
        use std::{process::Stdio, time::Duration};
        let mut child = tokio::process::Command::new("pwsh")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-File",
                "tests/pair-agent.ps1",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let (mut client, bridge) = tokio::io::duplex(16 * 1024);
        let (mut from, mut to) = tokio::io::split(bridge);
        let mut input = child.stdin.take().unwrap();
        let mut output = child.stdout.take().unwrap();
        let pump = async {
            tokio::select! {
                _ = tokio::io::copy(&mut from, &mut input) => (),
                _ = tokio::io::copy(&mut output, &mut to) => (),
            }
            drop(to);
            drop(from);
        };
        let check = async {
            let result = pair(
                &mut client,
                &"B".repeat(64),
                &"C".repeat(64),
                &"D".repeat(64),
                "TEST",
            )
            .await;
            drop(client);
            result
        };
        let (result, _) =
            tokio::time::timeout(Duration::from_secs(30), async { tokio::join!(check, pump) })
                .await
                .unwrap();
        assert_eq!(*result.unwrap(), "E".repeat(64));
        assert!(child.wait().await.unwrap().success());
    }

    #[test]
    fn signed_mac_round_trip() {
        for edge in [0u8, 1, 0x7f, 0x80, 0xff] {
            for last in [0, 1, 255] {
                let mut bytes = [0u8; 32];
                bytes[0] = edge;
                bytes[31] = last;
                assert_eq!(decode_tag(&encode_tag(&bytes)).unwrap(), bytes);
            }
        }
        assert_eq!(encode_tag(&[0xff; 32]), "-1");
        assert!(decode_tag("-0").is_err());
    }
}
