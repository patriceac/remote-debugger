//! Relay snapshots determine membership and labels, never local routes or state.
use super::hash;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;

#[derive(Deserialize, Serialize, PartialEq)]
pub(super) struct Row {
    fingerprint: String,
    name: String,
    platform: String,
}

impl From<rd_controller::Peer> for Row {
    fn from(peer: rd_controller::Peer) -> Self {
        Self {
            fingerprint: peer.fingerprint,
            name: peer.name,
            platform: peer.platform,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Request {
    controller_fingerprint: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    remove: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    approve: Option<Row>,
}

pub(super) fn body(
    local: String,
    remove: Option<String>,
    approve: Option<Value>,
) -> Option<Vec<u8>> {
    if !hash(&local) || remove.is_some() && approve.is_some() {
        return None;
    }
    let controller_fingerprint = local.to_ascii_uppercase();
    let remove = remove.map(|s| s.to_ascii_uppercase());
    if remove.as_deref().is_some_and(|s| !hash(s)) {
        return None;
    }
    let approve = match approve {
        Some(entry) => {
            let mut list =
                rd_controller::roster(&json!({"devices":[entry]}), &controller_fingerprint).ok()?;
            Some(Row::from(list.pop()?))
        }
        None => None,
    };
    serde_json::to_vec(&Request {
        controller_fingerprint,
        remove,
        approve,
    })
    .ok()
}

pub(super) fn snapshot(reply: Value, local: Option<&str>, remove: Option<&str>) -> Option<Value> {
    let list = rd_controller::roster(&reply, "").ok()?;
    if remove.is_some_and(|id| {
        list.iter()
            .any(|row| row.fingerprint.eq_ignore_ascii_case(id))
    }) {
        return None;
    }
    let rows: Vec<_> = list
        .into_iter()
        .filter(|row| !local.is_some_and(|id| row.fingerprint.eq_ignore_ascii_case(id)))
        .map(Row::from)
        .collect();
    Some(json!(rows))
}

pub(super) fn members(live: Vec<String>, rows: Vec<Row>) -> Value {
    let labels: HashMap<_, _> = rows
        .iter()
        .map(|r| (r.fingerprint.to_ascii_uppercase(), r))
        .collect();
    let matches: Vec<_> = live
        .iter()
        .enumerate()
        .filter_map(|(index, id)| {
            let row = labels.get(&id.to_ascii_uppercase())?;
            Some(json!({"index":index,"name":row.name,"platform":row.platform}))
        })
        .collect();
    json!(matches)
}

pub(super) fn reconcile(saved: Vec<Row>, rows: Vec<Row>) -> Value {
    let mut existing: HashMap<_, _> = saved
        .iter()
        .map(|r| (r.fingerprint.to_ascii_uppercase(), r))
        .collect();
    let upsert: Vec<_> = rows
        .iter()
        .filter(|row| {
            existing
                .remove(&row.fingerprint.to_ascii_uppercase())
                .is_none_or(|old| old.name != row.name || old.platform != row.platform)
        })
        .collect();
    let remove: Vec<_> = existing.values().map(|r| &r.fingerprint).collect();
    json!({"remove":remove,"upsert":upsert})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_confirmed_snapshot_can_clear_membership() {
        let id = "A".repeat(64);
        let row = json!({"name":"Phone (Android)","platform":"android","fingerprint":id});
        assert!(body(id.clone(), None, Some(row.clone())).is_none());
        assert!(snapshot(json!({}), None, None).is_none());
        assert!(snapshot(json!({"devices":[row,row]}), None, None).is_none());
        assert!(snapshot(json!({"devices":[row]}), None, Some(&id)).is_none());
        assert_eq!(
            snapshot(json!({"devices":[]}), None, Some(&id)),
            Some(json!([]))
        );
    }
}
