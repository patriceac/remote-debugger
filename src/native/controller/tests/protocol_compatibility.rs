//! Public protocol regression cases. All exchanges stay in memory.
use rd_controller::{
    pairing::{Exchange, Gate},
    wire,
};
use serde_json::json;

#[test]
fn closing_or_reopening_invalidates_a_reserved_pairing_code() {
    let mut gate = Gate::default();
    assert!(gate.reserve(0).is_none());
    gate.open(1);
    let code = gate.reserve(1).unwrap().to_owned();
    gate.open(2);
    assert!(!gate.complete(2, &code));
    let next = gate.reserve(2).unwrap().to_owned();
    gate.close();
    assert!(!gate.complete(2, &next));
    assert!(gate.reserve(2).is_none());
    assert!(!gate.open_private(3, Some("not an invitation")));
    assert!(gate.reserve(3).is_none());
}

#[test]
fn different_peer_or_application_cannot_confirm_the_exchange() {
    let peer = "A".repeat(64);
    let image = "B".repeat(64);
    for (other_peer, other_image) in [
        ("C".repeat(64), image.clone()),
        (peer.clone(), "D".repeat(64)),
    ] {
        let mut a = Exchange::new(true, "000123", &peer, &image).unwrap();
        let mut b = Exchange::new(false, "000123", &other_peer, &other_image).unwrap();
        for n in 1..=3 {
            let left = a.round(n).unwrap();
            let right = b.round(n).unwrap();
            a.receive(n, right).unwrap();
            b.receive(n, left).unwrap();
        }
        assert!(a.verify(&b.proof("").unwrap(), "").is_err());
        assert!(b.verify(&a.proof("session").unwrap(), "session").is_err());
    }
}

#[tokio::test]
async fn wire_rejects_truncation_and_never_partially_writes_an_oversized_value() {
    let payload = json!({"name":"café","offset":4_294_967_296u64});
    let mut frame = Vec::new();
    wire::send(&mut frame, &payload).await.unwrap();
    assert_eq!(
        frame.len() - 4,
        u32::from_be_bytes(frame[..4].try_into().unwrap()) as usize
    );
    assert_eq!(wire::read(&mut &frame[..]).await.unwrap(), payload);
    for end in [0, 3, 4, frame.len() - 1] {
        assert!(wire::read(&mut &frame[..end]).await.is_err());
    }
    frame.clear();
    assert!(
        wire::send(&mut frame, &"x".repeat(wire::MAX_FRAME))
            .await
            .is_err()
    );
    assert!(frame.is_empty());
}
