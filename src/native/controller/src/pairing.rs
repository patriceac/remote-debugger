//! Interoperate with Bouncy Castle on the existing pairing protocol.
//! Use the standard J-PAKE participant for all rounds and key confirmation.
//! This layer only converts wire representations and binds the transcript to
//! the already-pinned TLS certificate and the true running controller image.
mod cli;
mod gate;
use super::{denied, invalid, is_hex, wire};
pub use gate::Gate;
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

pub const PROTOCOL: &str = "RemoteDebugger.Pair.JPAKE.v2";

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
    fn parse(value: Value, count: usize, agent: bool) -> io::Result<Self> {
        let msg = serde_json::from_value::<Message>(value)
            .map_err(|_| invalid("Invalid pairing payload."))?;
        if msg.values.len() != count
            || msg
                .sender
                .strip_prefix(if agent { "controller-" } else { "agent-" })
                .is_none_or(|id| !is_hex(id, 32))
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

/// Shared wire exchange for the Rust controller and either side of the
/// Windows transport. The host can exchange public messages and request
/// proofs, but never receives the keying material or the channel key.
pub struct Exchange {
    participant: JPakeParticipant<rand::rngs::StdRng>,
    id: String,
    agent: bool,
    binding: String,
    material: Option<tc_zeroize::Zeroizing<Number>>,
    key: Option<Zeroizing<[u8; 32]>>,
}

impl Exchange {
    pub fn new(agent: bool, secret: &str, fingerprint: &str, binary: &str) -> io::Result<Self> {
        if !(is_hex(secret, 64) || secret.len() == 6 && secret.bytes().all(|b| b.is_ascii_digit()))
            || !is_hex(fingerprint, 64)
            || !is_hex(binary, 64)
        {
            return Err(denied());
        }
        let role = if agent { "agent" } else { "controller" };
        let id = format!("{role}-{}", uuid::Uuid::new_v4().simple());
        let mut participant = JPakeParticipant::new(rand::make_rng::<rand::rngs::StdRng>());
        participant
            .init(&JPakeParams::new(&id, secret.as_bytes()))
            .map_err(|_| denied())?;
        Ok(Self {
            participant,
            id,
            agent,
            binding: format!("{fingerprint}|{binary}").to_ascii_uppercase(),
            material: None,
            key: None,
        })
    }

    pub fn round(&mut self, round: u8) -> io::Result<Value> {
        let values = match round {
            1 => {
                let first = self
                    .participant
                    .create_round1_payload_to_send()
                    .map_err(|_| denied())?;
                let a = first.knowledge_proof_for_x1();
                let b = first.knowledge_proof_for_x2();
                vec![
                    encode(first.gx1()),
                    encode(first.gx2()),
                    encode(a.gv()),
                    encode(a.r()),
                    encode(b.gv()),
                    encode(b.r()),
                ]
            }
            2 => {
                let second = self
                    .participant
                    .create_round2_payload_to_send()
                    .map_err(|_| denied())?;
                let proof = second.knowledge_proof_for_x2s();
                vec![encode(second.a()), encode(proof.gv()), encode(proof.r())]
            }
            3 => {
                let material = self
                    .participant
                    .calculate_keying_material()
                    .map_err(|_| denied())?;
                let third = self
                    .participant
                    .create_round3_payload_to_send(&material)
                    .map_err(|_| denied())?;
                self.material = Some(material);
                vec![encode_tag(third.mac_tag())]
            }
            _ => return Err(invalid("Invalid pairing round.")),
        };
        Ok(json!({"participantId": self.id, "values": values}))
    }

    pub fn receive(&mut self, round: u8, value: Value) -> io::Result<()> {
        let count = match round {
            1 => 6,
            2 => 3,
            3 => 1,
            _ => return Err(invalid("Invalid pairing round.")),
        };
        // tc_jpake also enforces that all later rounds come from the same
        // participant validated in round one.
        let msg = Message::parse(value, count, self.agent)?;
        match round {
            1 => self
                .participant
                .validate_round1_payload_received(&JPakeRound1Payload::new(
                    &msg.sender,
                    number(&msg.values[0])?,
                    number(&msg.values[1])?,
                    msg.proof(2)?,
                    msg.proof(4)?,
                ))
                .map_err(|_| denied()),
            2 => self
                .participant
                .validate_round2_payload_received(&JPakeRound2Payload::new(
                    &msg.sender,
                    number(&msg.values[0])?,
                    msg.proof(1)?,
                ))
                .map_err(|_| denied()),
            _ => {
                let material = self.material.take().ok_or_else(denied)?;
                self.participant
                    .validate_round3_payload_received(
                        &JPakeRound3Payload::new(&msg.sender, decode_tag(&msg.values[0])?),
                        &material,
                    )
                    .map_err(|_| denied())?;
                let raw = Zeroizing::new(ArrayEncoding::<u8>::to_be(&*material));
                let offset = raw.iter().position(|v| *v != 0).ok_or_else(denied)?;
                let mut key = Zeroizing::new([0u8; 32]);
                Hkdf::<Sha256>::new(None, &raw[offset..])
                    .expand(format!("{PROTOCOL}|{}", self.binding).as_bytes(), &mut *key)
                    .map_err(|_| denied())?;
                self.key = Some(key);
                Ok(())
            }
        }
    }

    fn mac(&self, agent: bool, token: &str) -> io::Result<Hmac<Sha256>> {
        let key = self.key.as_ref().ok_or_else(denied)?;
        let mut mac = Hmac::<Sha256>::new_from_slice(key.as_ref()).map_err(|_| denied())?;
        let role = if agent { "agent" } else { "controller" };
        mac.update(format!("{PROTOCOL}|{role}|{}|", self.binding).as_bytes());
        mac.update(token.as_bytes());
        Ok(mac)
    }

    pub fn proof(&self, token: &str) -> io::Result<String> {
        Ok(hex::encode_upper(
            self.mac(self.agent, token)?.finalize().into_bytes(),
        ))
    }

    pub fn verify(&self, proof: &str, token: &str) -> io::Result<()> {
        if !is_hex(proof, 64) {
            return Err(denied());
        }
        self.mac(!self.agent, token)?
            .verify_slice(&hex::decode(proof).map_err(|_| denied())?)
            .map_err(|_| denied())
    }
}

pub(super) enum Credential<'a> {
    Ticket(&'a str),
    Code(&'a str),
}

impl<'a> Credential<'a> {
    fn parts(self) -> io::Result<(&'a str, Option<&'a str>)> {
        match self {
            Self::Ticket(ticket) if is_hex(ticket, 64) => Ok((ticket, Some(ticket))),
            Self::Code(code) if code.len() == 6 && code.bytes().all(|d| d.is_ascii_digit()) => {
                Ok((code, None))
            }
            _ => Err(denied()),
        }
    }
}

pub(super) async fn pair<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    credential: Credential<'_>,
    fingerprint: &str,
    binary: &str,
    machine: &str,
) -> io::Result<Zeroizing<String>> {
    Ok(pair_grant(stream, credential, fingerprint, binary, machine)
        .await?
        .0)
}

async fn pair_grant<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    credential: Credential<'_>,
    fingerprint: &str,
    binary: &str,
    machine: &str,
) -> io::Result<(Zeroizing<String>, bool)> {
    let (secret, ticket) = credential.parts()?;
    let mut exchange = Exchange::new(false, secret, fingerprint, binary)?;
    let round = exchange.round(1)?;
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
    exchange.receive(1, wire::reply(stream, &request.id).await?)?;
    for round in [2, 3] {
        wire::send(stream, &exchange.round(round)?).await?;
        exchange.receive(round, wire::read(stream).await?)?;
    }
    wire::send(stream, &json!({"proof":exchange.proof("")?})).await?;
    let mut grant = wire::reply(stream, &request.id).await?;
    let Value::String(token) = grant["token"].take() else {
        return Err(denied());
    };
    let token = Zeroizing::new(token);
    if !is_hex(&token, 64) {
        return Err(denied());
    }
    exchange.verify(grant["proof"].as_str().ok_or_else(denied)?, &token)?;
    Ok((token, grant["platform"] == "android"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lan_code_never_becomes_a_private_ticket() {
        assert_eq!(
            Credential::Code("012345").parts().unwrap(),
            ("012345", None)
        );
        assert!(Credential::Code("12345A").parts().is_err());
        assert!(Credential::Code(&"A".repeat(64)).parts().is_err());
        assert!(Credential::Ticket("012345").parts().is_err());
    }
    #[tokio::test]
    async fn private_pairing_uses_the_bound_ticket_and_verifies_both_wire_proofs() -> io::Result<()>
    {
        let (mut client, mut receiver) = tokio::io::duplex(16 * 1024);
        let ticket = "B".repeat(64);
        let pin = "C".repeat(64);
        let binary = "D".repeat(64);
        let token = "E".repeat(64);
        let server = async {
            let request = wire::read(&mut receiver).await?;
            let args = &request["args"];
            assert_eq!(request["operation"], "pair.v2");
            assert_eq!(args["protocol"], "RemoteDebugger.Pair.JPAKE.v2");
            assert_eq!(args["binarySha256"], binary);
            assert_eq!(request["binarySha256"], binary);
            assert_eq!(args["ticket"], ticket);
            assert_eq!(request["token"], "");
            let mut agent = Exchange::new(true, &ticket, &pin, &binary)?;
            let reply = |data: Value| json!({"id":request["id"],"ok":true,"data":data});
            let first = agent.round(1)?;
            agent.receive(1, args["round"].clone())?;
            wire::send(&mut receiver, &reply(first)).await?;
            for round in [2, 3] {
                let local = agent.round(round)?;
                agent.receive(round, wire::read(&mut receiver).await?)?;
                wire::send(&mut receiver, &local).await?;
            }
            let proof = wire::read(&mut receiver).await?;
            agent.verify(proof["proof"].as_str().ok_or_else(denied)?, "")?;
            wire::send(
                &mut receiver,
                &reply(json!({"token":token,"proof":agent.proof(&token)?})),
            )
            .await
        };
        let request = pair(
            &mut client,
            Credential::Ticket(&ticket),
            &pin,
            &binary,
            "TEST",
        );
        let (grant, ()) = tokio::time::timeout(std::time::Duration::from_secs(30), async {
            tokio::try_join!(request, server)
        })
        .await
        .map_err(|_| io::ErrorKind::TimedOut)??;
        assert_eq!(*grant, token);
        Ok(())
    }

    #[test]
    fn both_roles_confirm_the_same_grant_only_after_round_three() {
        let pin = "A".repeat(64);
        let binary = "b".repeat(64);
        let mut agent = Exchange::new(true, "000123", &pin, &binary).unwrap();
        let mut client = Exchange::new(false, "000123", &pin, &binary.to_uppercase()).unwrap();
        for n in 1..=3 {
            let a = agent.round(n).unwrap();
            let b = client.round(n).unwrap();
            assert!(client.proof("").is_err());
            agent.receive(n, b).unwrap();
            client.receive(n, a).unwrap();
        }
        agent.verify(&client.proof("").unwrap(), "").unwrap();
        let proof = agent.proof("token").unwrap();
        client.verify(&proof, "token").unwrap();
        assert!(client.verify(&proof, "other").is_err());
        assert!(agent.verify(&proof, "token").is_err());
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
