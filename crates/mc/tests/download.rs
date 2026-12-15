//! `mc download`: streamed to a file or stdout, checked against
//! `X-Content-SHA256`, never overwriting or escaping the target directory.

use std::path::Path;

use serde_json::json;
use sqlx::PgPool;
use test_support::mc::{Mc, Server, fake_server};

const BYTES: &[u8] = b"%PDF-1.4 march";
/// SHA-256 of `BYTES` (from `sha256sum`).
const SHA256: &str = "f9b98f03797fcc03bd25f39e20d5b5223c2f8aa5bff3742d2b83036ab3f47c2b";

fn entries(dir: &Path) -> anyhow::Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        names.push(entry?.file_name().to_string_lossy().into_owned());
    }
    names.sort();
    Ok(names)
}

#[sqlx::test(migrator = "mission_control::db::MIGRATOR")]
async fn download_saves_the_original_under_its_name(db: PgPool) -> anyhow::Result<()> {
    let server = Server::start(db).await?;
    let token = server.admin().await?;
    let id = server.add("March bill.pdf", BYTES, json!({})).await?;
    let dir = tempfile::tempdir().unwrap();

    let out = server
        .mc(&token)
        .current_dir(dir.path())
        .run(["download", &id.to_string()])
        .await?;

    let body = out.assert_code(0).json()?;
    let saved = dir.path().join("March bill.pdf");
    assert_eq!(std::fs::read(&saved).unwrap(), BYTES);
    assert_eq!(
        entries(dir.path())?,
        ["March bill.pdf"],
        "no partial file left"
    );
    assert_eq!(body["id"], id);
    assert_eq!(body["filename"], "March bill.pdf");
    assert_eq!(body["mime"], "application/pdf");
    assert_eq!(body["size_bytes"], BYTES.len());
    assert_eq!(body["sha256"], SHA256);
    assert_eq!(
        Path::new(body["path"].as_str().unwrap()),
        saved.canonicalize().unwrap()
    );
    Ok(())
}

#[sqlx::test(migrator = "mission_control::db::MIGRATOR")]
async fn download_refuses_to_overwrite_without_force(db: PgPool) -> anyhow::Result<()> {
    let server = Server::start(db).await?;
    let token = server.admin().await?;
    let id = server.add("march.pdf", BYTES, json!({})).await?.to_string();
    let dir = tempfile::tempdir().unwrap();
    let existing = dir.path().join("march.pdf");
    std::fs::write(&existing, b"keep me").unwrap();

    let out = server
        .mc(&token)
        .current_dir(dir.path())
        .run(["download", &id])
        .await?;
    out.assert_code(2);
    assert!(out.stderr.contains("--force"), "{}", out.stderr);
    assert_eq!(std::fs::read(&existing).unwrap(), b"keep me");
    assert_eq!(entries(dir.path())?, ["march.pdf"]);

    server
        .mc(&token)
        .current_dir(dir.path())
        .run(["download", &id, "--force"])
        .await?
        .assert_code(0);
    assert_eq!(std::fs::read(&existing).unwrap(), BYTES);
    Ok(())
}

#[sqlx::test(migrator = "mission_control::db::MIGRATOR")]
async fn download_out_path_directory_or_stdout(db: PgPool) -> anyhow::Result<()> {
    let server = Server::start(db).await?;
    let token = server.admin().await?;
    let id = server.add("march.pdf", BYTES, json!({})).await?.to_string();
    let dir = tempfile::tempdir().unwrap();

    let path = dir.path().join("renamed.bin");
    let out = server
        .mc(&token)
        .run(["download", &id, "--out", path.to_str().unwrap()])
        .await?;
    assert_eq!(out.assert_code(0).json()?["filename"], "march.pdf");
    assert_eq!(std::fs::read(&path).unwrap(), BYTES);

    let sub = dir.path().join("sub");
    std::fs::create_dir(&sub).unwrap();
    server
        .mc(&token)
        .run(["download", &id, "--out", sub.to_str().unwrap()])
        .await?
        .assert_code(0);
    assert_eq!(std::fs::read(sub.join("march.pdf")).unwrap(), BYTES);

    let out = server
        .mc(&token)
        .run(["download", &id, "--out", "-"])
        .await?;
    out.assert_code(0);
    assert_eq!(out.stdout, BYTES, "raw bytes and no JSON");
    Ok(())
}

#[sqlx::test(migrator = "mission_control::db::MIGRATOR")]
async fn download_of_a_missing_document_or_original_is_not_found(db: PgPool) -> anyhow::Result<()> {
    let server = Server::start(db).await?;
    let token = server.admin().await?;
    let id = server.add("march.pdf", BYTES, json!({})).await?.to_string();
    let dir = tempfile::tempdir().unwrap();

    let out = server
        .mc(&token)
        .current_dir(dir.path())
        .run(["download", "999"])
        .await?;
    out.assert_code(6);

    // Lose the original from the store.
    for entry in walk(server.harness.originals.path())? {
        std::fs::remove_file(entry).unwrap();
    }
    let out = server
        .mc(&token)
        .current_dir(dir.path())
        .run(["download", &id])
        .await?;
    out.assert_code(6);
    assert!(out.stderr.contains("original_missing"), "{}", out.stderr);
    assert!(entries(dir.path())?.is_empty());
    Ok(())
}

fn walk(dir: &Path) -> anyhow::Result<Vec<std::path::PathBuf>> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            files.extend(walk(&path)?);
        } else {
            files.push(path);
        }
    }
    Ok(files)
}

fn mc_at(endpoint: &str, cwd: &Path) -> Mc {
    Mc::new(cwd)
        .env("MC_ENDPOINT", endpoint)
        .env("MC_TOKEN", "mc_example")
}

#[tokio::test]
async fn sha256_mismatch_deletes_the_partial_file() -> anyhow::Result<()> {
    let url = fake_server(
        "HTTP/1.1 200 OK\r\nContent-Type: application/pdf\r\n\
         Content-Disposition: attachment; filename=\"march.pdf\"\r\n\
         X-Content-SHA256: 0000000000000000000000000000000000000000000000000000000000000000",
        BYTES,
    )
    .await?;
    let dir = tempfile::tempdir().unwrap();

    let out = mc_at(&url, dir.path()).run(["download", "1"]).await?;

    out.assert_code(9);
    assert!(out.stdout.is_empty());
    assert!(out.stderr.contains("SHA-256"), "{}", out.stderr);
    assert!(
        entries(dir.path())?.is_empty(),
        "{:?}",
        entries(dir.path())?
    );

    let out = mc_at(&url, dir.path())
        .run(["download", "1", "--out", "-"])
        .await?;
    out.assert_code(9);
    Ok(())
}

#[tokio::test]
async fn missing_sha256_header_fails_the_check() -> anyhow::Result<()> {
    let url = fake_server(
        "HTTP/1.1 200 OK\r\nContent-Disposition: attachment; filename=\"march.pdf\"",
        BYTES,
    )
    .await?;
    let dir = tempfile::tempdir().unwrap();

    mc_at(&url, dir.path())
        .run(["download", "1"])
        .await?
        .assert_code(9);
    assert!(entries(dir.path())?.is_empty());
    Ok(())
}

#[tokio::test]
async fn hostile_filenames_stay_inside_the_target_directory() -> anyhow::Result<()> {
    let parent = tempfile::tempdir().unwrap();
    let dir = parent.path().join("work");
    std::fs::create_dir(&dir).unwrap();
    for (disposition, expected) in [
        (
            "attachment; filename=\"x\"; filename*=UTF-8''..%2F..%2Fevil.sh",
            "evil.sh",
        ),
        ("attachment; filename=\"..\\\\evil2.sh\"", "evil2.sh"),
        ("attachment; filename=\".bashrc\"", "_bashrc"),
        ("attachment; filename=\"..\"", "document-7"),
        ("attachment", "document-7"),
    ] {
        let url = fake_server(
            &format!(
                "HTTP/1.1 200 OK\r\nContent-Disposition: {disposition}\r\n\
                 X-Content-SHA256: {SHA256}"
            ),
            BYTES,
        )
        .await?;

        let out = mc_at(&url, &dir).run(["download", "7"]).await?;

        let body = out.assert_code(0).json()?;
        assert_eq!(body["filename"], expected, "{disposition}");
        assert_eq!(std::fs::read(dir.join(expected)).unwrap(), BYTES);
        std::fs::remove_file(dir.join(expected)).unwrap();
        assert_eq!(entries(parent.path())?, ["work"], "{disposition}");
    }
    Ok(())
}
