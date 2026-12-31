use super::*;
use rd_controller::file_transfer as bulk;
use serde_json::json;
use std::fs;
use tokio::io::duplex;

const ID: &str = "bbd2d69fbb084117b40961a50d34aa44";

fn files(root: &Path) -> Files {
    let desktop = root.join("chosen folder");
    Files {
        locations: Locations {
            workspace: root.join("agent").join("workspace"),
            scratch: root.join("agent").join("transfers"),
            desktop: Some(desktop.clone()),
            folders: vec![desktop],
        },
        uploads: Default::default(),
        receipts: Default::default(),
    }
}

fn request(op: &str, args: Value) -> Value {
    json!({"id":"test","operation":op,"args":args})
}

async fn call(files: &Files, op: &str, args: Value) -> Value {
    let id = rd_desktop_cli::request_id().unwrap();
    let result = call_id(files, &id, op, args).await;
    if result["ok"] != true {
        assert_eq!(result["error"], "operation_failed")
    }
    result
}

async fn call_id(files: &Files, id: &str, op: &str, args: Value) -> Value {
    let (mut client, mut server) = duplex(8192);
    let response = async {
        let mut message = request(op, args);
        message["id"] = json!(id);
        let sent = files.handle(&mut server, &message, || true).await.unwrap();
        drop(server);
        sent
    };
    let (sent, received) = tokio::join!(response, wire::read(&mut client));
    let reply = received.unwrap();
    assert_eq!(reply["id"], id);
    assert_eq!(reply, sent);
    reply
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn controller_upload_and_resumed_download_share_frames_and_hashes() {
    let root = tempfile::tempdir().unwrap();
    let files = files(root.path());
    let bytes = vec![43; bulk::CHUNK + 7];
    let hash = rd_update_job::digest(&bytes[..]).unwrap();
    let size = bytes.len() as u64;
    let target = root.path().join("chosen folder").join("sample.txt");
    let begin = json!({"transfer":ID,"path":target,"sha256":hash,"size":size,"overwrite":false});
    assert_eq!(
        call(&files, "upload.begin", begin).await["data"]["offset"],
        0
    );
    let (mut client, mut server) = duplex(8192);
    let upload = request("file.upload", json!({"transfer":ID}));
    let sender = async {
        let ready = wire::reply(&mut client, "test").await.unwrap();
        assert_eq!(ready, json!({"offset":0,"size":size}));
        bulk::send(&mut &bytes[..], &mut client, 0, size, &mut |_| {})
            .await
            .unwrap();
        wire::reply(&mut client, "test").await.unwrap()
    };
    let (response, committed) = tokio::join!(files.handle(&mut server, &upload, || true), sender);
    assert_eq!(response.unwrap()["data"], committed);
    assert_eq!(committed["sha256"], hash);
    assert_eq!(fs::read(&target).unwrap(), bytes);
    assert_eq!(
        call(&files, "file.info", json!({"path":target})).await["data"],
        committed
    );
    let list = call(&files, "files", json!({"path":target.parent()})).await;
    assert_eq!(list["data"][0]["path"], json!(target));

    for (prior, expected) in [(&hash[..], 7), ("wrong", 0)] {
        let download = request(
            "file.download",
            json!({"path":target,"offset":7,"sha256":prior}),
        );
        let receiver = async {
            let ready = wire::reply(&mut client, "test").await.unwrap();
            assert_eq!(ready, json!({"offset":expected,"size":size,"sha256":hash}));
            let mut out = Vec::new();
            bulk::receive(&mut client, &mut out, expected, size, &mut |_| {})
                .await
                .unwrap();
            assert_eq!(out, bytes[expected as usize..]);
            wire::reply(&mut client, "test").await.unwrap()
        };
        let (response, done) =
            tokio::join!(files.handle(&mut server, &download, || true), receiver);
        assert_eq!(response.unwrap()["data"], done);
        assert_eq!(done, json!({"verified":true,"sha256":hash}));
    }
}

#[tokio::test]
async fn reservations_are_grant_local_and_commit_rechecks_bytes_and_overwrite() {
    let root = tempfile::tempdir().unwrap();
    let live = files(root.path());
    let target = live.locations.workspace.join("sample.txt");
    let hash = rd_update_job::digest(&b"new"[..]).unwrap();
    let mut begin =
        json!({"transfer":ID,"path":"sample.txt","size":3,"sha256":hash,"overwrite":false});
    let token = json!({"transfer":ID});
    for _ in 0..2 {
        assert_eq!(
            call(&live, "upload.begin", begin.clone()).await["data"]["offset"],
            0
        );
    }
    assert_eq!(
        call(&files(root.path()), "upload.status", token.clone()).await["ok"],
        false
    );
    let chunk = json!({"transfer":ID,"offset":0,"data":"bmV3"});
    for _ in 0..2 {
        assert_eq!(
            call(&live, "upload.chunk", chunk.clone()).await["data"]["offset"],
            3
        );
    }
    let wrong = json!({"transfer":ID,"offset":0,"data":"YmFk"});
    assert_eq!(
        call(&live, "upload.chunk", wrong.clone()).await["ok"],
        false
    );
    fs::create_dir_all(target.parent().unwrap()).unwrap();
    fs::write(&target, b"keep").unwrap();
    assert_eq!(
        call(&live, "upload.commit", token.clone()).await["ok"],
        false
    );
    begin["overwrite"] = true.into();
    assert_eq!(
        call(&live, "upload.begin", begin.clone()).await["ok"],
        false
    );
    assert_eq!(call(&live, "upload.abort", token.clone()).await["ok"], true);
    for (data, expected) in [(wrong, false), (chunk, true)] {
        assert_eq!(call(&live, "upload.begin", begin.clone()).await["ok"], true);
        assert_eq!(call(&live, "upload.chunk", data).await["ok"], true);
        let id = rd_desktop_cli::request_id().unwrap();
        let result = call_id(&live, &id, "upload.commit", token.clone()).await;
        assert_eq!(result["ok"], expected);
        assert_eq!(
            call_id(&live, &id, "upload.commit", token.clone()).await,
            result
        );
        assert_eq!(
            call_id(&live, &id, "upload.abort", token.clone()).await["error"],
            "id_conflict"
        );
        assert_eq!(
            fs::read(&target).unwrap(),
            if expected { &b"new"[..] } else { &b"keep"[..] }
        );
        assert_eq!(
            call(&live, "upload.status", token.clone()).await["ok"],
            false
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn manifests_preflight_every_item_and_limit_placement_to_the_desktop() {
    let root = tempfile::tempdir().unwrap();
    let files = files(root.path());
    let folder = files.locations.workspace.join("folder");
    let desktop = files.locations.desktop.as_ref().unwrap();
    fs::create_dir_all(folder.join("empty")).unwrap();
    fs::write(folder.join("café.txt"), b"new").unwrap();
    let entries = call(&files, "files.manifest", json!({"paths":["folder"]})).await["data"].clone();
    assert_eq!(entries.as_array().unwrap().len(), 3);
    assert_eq!(entries[1]["relativePath"], r"folder\café.txt");
    let mut args = json!({"directory":desktop,"entries":entries});
    args["entries"][2]["relativePath"] = json!(r"folder\..\escape");
    assert_eq!(
        call(&files, "files.createDirectories", args.clone()).await["ok"],
        false
    );
    assert!(!desktop.exists());
    args["entries"] = entries;
    assert_eq!(
        call(&files, "files.createDirectories", args.clone()).await["ok"],
        true
    );
    assert!(desktop.join("folder/empty").is_dir());
    fs::write(desktop.join("folder/café.txt"), b"old").unwrap();
    assert_eq!(
        call(&files, "files.conflicts", args).await["data"],
        json!([r"folder\café.txt"])
    );
    let items = |names: Value| {
        files
            .locations
            .desktop_items(&json!({"directory":desktop,"names":names}))
    };
    assert_eq!(
        items(json!(["folder", "FOLDER"])).unwrap(),
        [desktop.join("folder")]
    );
    assert!(items(json!(["folder/child"])).is_err());
    for name in [
        "../escape",
        "a:stream",
        "nested/NUL.txt",
        r"\\host\share\x",
        r"C:\Windows\file",
        "trailing.",
    ] {
        assert!(files.locations.resolve(name, false).is_err());
    }
}

#[tokio::test]
async fn revoked_grant_cancels_stalled_transfer_without_publication() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let root = tempfile::tempdir().unwrap();
    let files = files(root.path());
    let begin = json!({"transfer":ID,"path":"pending.txt","sha256":"0".repeat(64),"size":1});
    assert_eq!(call(&files, "upload.begin", begin).await["ok"], true);
    let (mut client, mut server) = duplex(512);
    let current = AtomicBool::new(true);
    let transfer = request("file.upload", json!({"transfer":ID}));
    let cancel = async {
        wire::reply(&mut client, "test").await.unwrap();
        current.store(false, Ordering::SeqCst);
    };
    let (result, _) = tokio::join!(
        files.handle(&mut server, &transfer, || current.load(Ordering::SeqCst)),
        cancel
    );
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
    assert!(!files.locations.workspace.join("pending.txt").exists());
    drop(files);
    assert_eq!(
        fs::read_dir(root.path().join("agent/transfers"))
            .unwrap()
            .count(),
        0
    );
}
