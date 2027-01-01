use super::*;
use serde_json::{Value, json};

fn id(n: u32) -> String {
    format!("{n:064X}")
}
fn pc(n: u32) -> Peer {
    Peer {
        fingerprint: id(n),
        platform: "windows".into(),
        online: true,
        state: "available".into(),
        version: "0.12.0".into(),
        sha256: id(100),
        independent_updater: true,
        ..Default::default()
    }
}
fn fleet(peers: &[Peer]) -> Fleet {
    let mut result = Fleet::new(Release::new("0.12.1.0", &id(101), 200 << 20).unwrap());
    result.reconcile(peers, None);
    result
}
fn row(n: u32, minute: u8, state: &str) -> Value {
    json!({"fingerprint":id(n), "updater":id(n+200), "state":state, "updaterVersion":"1.1.1",
        "version":"0.12.1", "sha256":id(101), "reportedUtc":format!("2026-03-05T05:{minute:02}:00.000Z")})
}
fn part(minute: u8, count: i32) -> Value {
    let mut data = row(1, 1, "ready");
    data["progressUtc"] = json!(format!("2026-03-05T05:{minute:02}:00.000Z"));
    data["downloadSha256"] = json!(id(101));
    data["downloadedBytes"] = json!(count * (16 << 20));
    data
}
fn observe(f: &mut Fleet, rows: Vec<Value>, now: Instant) -> Vec<Check> {
    let reply = Value::Array(rows);
    f.observe(&reports::parse(&reply).unwrap(), now)
}
fn following() -> (Fleet, Instant) {
    let mut f = fleet(&[pc(1)]);
    let now = Instant::now();
    f.queue(None, now);
    let checks = observe(&mut f, vec![row(1, 1, "ready")], now);
    f.acknowledge(
        checks.into_iter().next().unwrap(),
        Acknowledgment::Requested,
    );
    (f, Instant::now())
}

#[test]
fn an_unverified_host_cannot_start_a_feed_check_even_with_eligible_peers() {
    let mut f = fleet(&[pc(1)]);
    assert!(!f.can_start());
    assert_eq!(f.start(Some(&id(1))), Err(Blocked::UnverifiedHost));
    assert!(!f.busy() && f.next_poll().is_none());
    assert_eq!(f.rows()[0].state, "available");
}

#[test]
#[ignore = "requires a signed installed host and its independently pinned publisher"]
fn installed_host_checks_its_image_before_selecting_enrolled_receivers() {
    let root = std::path::PathBuf::from(std::env::var_os("RD_TEST_HOST_DIR").unwrap());
    let publisher = std::env::var("RD_PUBLISHER_PIN").unwrap();
    assert!(Fleet::installed(&root, &"0".repeat(64)).is_err());
    let mut batch = Fleet::installed(&root, &publisher).unwrap();
    let mut legacy = pc(2);
    legacy.independent_updater = false;
    batch.reconcile(&[pc(1), legacy], None);
    assert_eq!(batch.start(None), Ok(Some(id(1))));
    let checks = observe(&mut batch, vec![row(1, 1, "ready")], Instant::now());
    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0].fingerprint(), id(1));
}

#[test]
fn signed_feed_batch_follows_receipts_without_installing_a_payload() {
    let mut f = fleet(&[pc(1)]);
    f.verified_host = true;
    assert_eq!(f.start(None), Ok(Some(id(1))));
    let now = Instant::now();
    let mut checks = observe(&mut f, vec![row(1, 1, "ready")], now);
    assert_eq!(checks.len(), 1);
    let check = checks.pop().unwrap();
    assert_eq!(check.fingerprint(), id(1));
    assert_eq!(check.updater(), id(201));
    f.acknowledge(check, Acknowledgment::Requested);
    assert_eq!(f.rows()[0].state, "checking");
    observe(
        &mut f,
        vec![row(1, 2, "ready")],
        now + Duration::from_secs(5),
    );
    assert_eq!(f.rows()[0].state, "current");
    assert!(!f.busy());
}

#[test]
fn bounded_jobs_skip_unsupported_targets_and_reject_stale_acknowledgments() {
    let now = Instant::now();
    let mut targets: Vec<_> = (1..=12).map(pc).collect();
    targets[6].online = false;
    targets[7].platform = "android".into();
    targets[8].independent_updater = false;
    targets[9].state = "busy".into();
    targets[10].state = "scheduled".into();
    let mut f = fleet(&targets);
    f.reconcile(&targets, Some(&id(12)));
    assert_eq!(f.queue(Some(&id(8)), now), None);
    assert_eq!(f.jobs.len(), 6);
    let snapshot = || (1..=12).map(|i| row(i, 1, "ready")).collect();
    let mut checks = observe(&mut f, snapshot(), now);
    assert_eq!(checks.len(), 4);
    assert_eq!(checks[0].fingerprint(), id(1));
    assert_eq!(checks[0].updater(), id(201));
    f.acknowledge(checks.pop().unwrap(), Acknowledgment::Rejected);
    let next = observe(&mut f, snapshot(), now);
    assert_eq!(next.len(), 1);
    assert_eq!(next[0].fingerprint(), id(5));
    f.acknowledge(checks.pop().unwrap(), Acknowledgment::Requested);
    f.cancel();
    assert_eq!(f.selected(&id(3)).unwrap().state, "pending");
    assert_eq!(f.selected(&id(6)).unwrap().detail, "TransferPaused");
    f.reconcile(&targets, None);
    assert_eq!(f.queue(Some(&id(8)), now), Some(id(1)));
    let _next = observe(&mut f, snapshot(), now);
    f.acknowledge(checks.remove(0), Acknowledgment::Requested);
    assert_eq!(f.selected(&id(1)).unwrap().state, "preparing");
    f.reconcile(&[], None);
    assert!(!f.busy());
}

#[test]
fn download_uses_contiguous_whole_chunks_and_a_fresh_installation_receipt() {
    let (mut f, start) = following();
    let mut wrong = part(4, 5);
    wrong["downloadSha256"] = json!(id(100));
    let mut fractional = part(5, 2);
    fractional["downloadedBytes"] = json!((32 << 20) + 1);
    let mut untrusted = part(5, 2);
    untrusted["progressUtc"] = json!("not a timestamp");
    for (minute, data, expected) in [
        (5, part(2, 0), 0),
        (15, part(3, 1), 8),
        (20, part(3, 2), 8),
        (25, wrong, 8),
        (26, fractional, 8),
        (27, untrusted, 8),
        (30, part(5, 13), 8),
        (35, part(6, 12), 96),
    ] {
        let now = start + Duration::from_secs(minute * 60);
        f.expire(now);
        observe(&mut f, vec![data], now);
        assert!(f.busy());
        assert_eq!(f.rows()[0].percent, expected);
        assert_eq!(f.progress(&id(1)).unwrap().percent, Some(expected));
    }
    assert_eq!(f.rows()[0].detail, "192.0/200.0 MiB");
    let now = start + Duration::from_secs(36 * 60);
    observe(&mut f, vec![row(1, 7, "installing")], now);
    let step = f.progress(&id(1)).unwrap();
    assert_eq!(step.stage, "restarting");
    assert_eq!(step.percent, None);
    assert_eq!(
        step.completed,
        ["hashing", "preparing", "transferring", "verifying"]
    );
    assert_eq!(f.rows()[0].version, "0.12.0");
    observe(&mut f, vec![row(1, 8, "installed")], now);
    assert_eq!(f.rows()[0].version, "0.12.1");
    assert_eq!(f.rows()[0].percent, 100);
    assert_eq!(f.rows()[0].state, "current");
    assert!(!f.busy());
}

#[test]
fn retryable_download_failure_is_distinct_from_failed_swap() {
    let (mut f, now) = following();
    observe(&mut f, vec![row(1, 2, "failed")], now);
    assert_eq!(f.rows()[0].detail, "UpdateRetrying");
    let mut download = part(3, 1);
    download["reportedUtc"] = row(1, 2, "failed")["reportedUtc"].clone();
    observe(&mut f, vec![download], now);
    assert_eq!(f.rows()[0].percent, 8);
    observe(&mut f, vec![row(1, 4, "installing")], now);
    observe(&mut f, vec![row(1, 5, "failed")], now);
    assert_eq!(f.rows()[0].state, "failed");
    assert_eq!(f.rows()[0].sha256, id(100));
    assert!(!f.busy());
}

#[test]
fn silence_or_changed_identity_cannot_confirm_or_fail_an_installation() {
    let (mut f, start) = following();
    f.expire(start + Duration::from_secs(180));
    assert!(f.busy());
    f.expire(start + Duration::from_secs(1800));
    assert_eq!(f.rows()[0].state, "pending");
    let mut replaced = row(1, 3, "installed");
    replaced["updater"] = json!(id(500));
    for row in [row(2, 2, "installed"), replaced] {
        let (mut f, now) = following();
        observe(&mut f, vec![row], now);
        assert_eq!(f.rows()[0].state, "pending");
        assert_eq!(f.rows()[0].sha256, id(100));
    }
}

#[test]
fn only_matching_receipts_confirm_hidden_service_readiness() {
    let mut peer = pc(1);
    peer.hidden_service = true;
    peer.state = "failed".into();
    peer.sha256 = id(101);
    peer.version = "0.12.1.0".into();
    for (n, state, hash, expected) in [
        (1, "installed", 101, "current"),
        (1, "ready", 101, "current"),
        (1, "installing", 101, "failed"),
        (1, "ready", 100, "failed"),
        (2, "installed", 101, "failed"),
    ] {
        let mut data = row(n, 1, state);
        data["sha256"] = json!(id(hash));
        let reply = json!([data]);
        let mut rows = [peer.clone()];
        reports::confirm(&mut rows, &reports::parse(&reply).unwrap());
        assert_eq!(rows[0].state, expected);
    }
    assert!(reports::parse(&json!([row(1, 1, "ready"), row(1, 2, "installed")])).is_err());
}
