//! mc and the server agree on the rules for new documents and records.
//! Each case is one request written twice: as `mc` arguments and as the
//! raw form or JSON a bot would send. mc runs against a dead port, so a
//! refusal (exit 2) can only be local; the server gets the same request
//! over HTTP. Both must accept it, or both must name the same code; for an
//! upload, mc's first line must also be the server's message word for word
//! (every problem, in order).

use anyhow::Context;
use mission_control::description::Description;
use mission_control::ingest::{Amount, Metadata};
use mission_control::validation::check_new_document;
use serde_json::{Value, json};
use sqlx::PgPool;
use test_support::api::Api;
use test_support::mc::Mc;

const DEAD: &str = "http://127.0.0.1:9";
const TOKEN: &str = "mc_parity_token_never_sent";
/// Stands for a description one character over the limit (2001 x's).
const LONG: &str = "<too long>";

fn expand(value: &str) -> String {
    if value == LONG {
        "x".repeat(mc_rules::MAX_DESCRIPTION_CHARS + 1)
    } else {
        value.to_owned()
    }
}

/// mc's arguments after `upload FILE`, the form fields the server gets,
/// and the code both must answer with (`None`: both accept).
struct Upload {
    mc: &'static [&'static str],
    form: &'static [(&'static str, &'static str)],
    code: Option<&'static str>,
}

const UPLOADS: &[Upload] = &[
    Upload {
        mc: &["--description", "A note."],
        form: &[("description", "A note.")],
        code: None,
    },
    Upload {
        mc: &[],
        form: &[],
        code: Some("description_required"),
    },
    Upload {
        mc: &["--description", "  "],
        form: &[("description", "  ")],
        code: Some("description_required"),
    },
    Upload {
        mc: &["--description", "A bill.", "--doc-type", "bill"],
        form: &[("description", "A bill."), ("doc_type", "bill")],
        code: Some("amounts_required"),
    },
    Upload {
        mc: &["--description", "A receipt.", "--doc-type", " RECEIPT "],
        form: &[("description", "A receipt."), ("doc_type", " RECEIPT ")],
        code: Some("amounts_required"),
    },
    Upload {
        mc: &[
            "--description",
            "An invoice.",
            "--doc-type",
            "Invoice",
            "--amount",
            "42.50:CAD:total",
        ],
        form: &[
            ("description", "An invoice."),
            ("doc_type", "Invoice"),
            (
                "amounts",
                r#"[{"label": "total", "amount": "42.50", "currency": "CAD"}]"#,
            ),
        ],
        code: None,
    },
    Upload {
        mc: &[
            "--description",
            "A statement.",
            "--doc-type",
            "statement",
            "--amount",
            "12.00:CAD:total",
        ],
        form: &[
            ("description", "A statement."),
            ("doc_type", "statement"),
            (
                "amounts",
                r#"[{"label": "total", "amount": "12.00", "currency": "CAD"}]"#,
            ),
        ],
        code: Some("amounts_required"),
    },
    Upload {
        mc: &[
            "--description",
            "A statement.",
            "--doc-type",
            "Statement",
            "--amount",
            "2726.46:CAD:Closing_Balance",
        ],
        form: &[
            ("description", "A statement."),
            ("doc_type", "Statement"),
            (
                "amounts",
                r#"[{"label": "Closing_Balance", "amount": "2726.46", "currency": "CAD"}]"#,
            ),
        ],
        code: None,
    },
    Upload {
        mc: &["--description", "A note.", "--amount", "12,50:CAD"],
        form: &[
            ("description", "A note."),
            ("amounts", r#"[{"amount": "12,50", "currency": "CAD"}]"#),
        ],
        code: Some("invalid_amount"),
    },
    Upload {
        mc: &["--description", "A note.", "--amount", "1.00000:CAD"],
        form: &[
            ("description", "A note."),
            ("amounts", r#"[{"amount": "1.00000", "currency": "CAD"}]"#),
        ],
        code: Some("invalid_amount"),
    },
    Upload {
        mc: &[
            "--description",
            "A note.",
            "--amount",
            "1234567890123456:CAD",
        ],
        form: &[
            ("description", "A note."),
            (
                "amounts",
                r#"[{"amount": "1234567890123456", "currency": "CAD"}]"#,
            ),
        ],
        code: Some("invalid_amount"),
    },
    Upload {
        mc: &["--description", "A note.", "--amount", "1.5:dollars"],
        form: &[
            ("description", "A note."),
            ("amounts", r#"[{"amount": "1.5", "currency": "dollars"}]"#),
        ],
        code: Some("invalid_currency"),
    },
    Upload {
        mc: &["--description", "A note.", "--amount", "1.5"],
        form: &[
            ("description", "A note."),
            ("amounts", r#"[{"amount": "1.5"}]"#),
        ],
        code: Some("invalid_currency"),
    },
    // Several problems: all are reported, the description first, then
    // each amount in order, then the required amounts.
    Upload {
        mc: &["--description", " ", "--amount", "12,50:CAD"],
        form: &[
            ("description", " "),
            ("amounts", r#"[{"amount": "12,50", "currency": "CAD"}]"#),
        ],
        code: Some("description_required"),
    },
    Upload {
        mc: &["--description", LONG, "--amount", "12,50:CAD"],
        form: &[
            ("description", LONG),
            ("amounts", r#"[{"amount": "12,50", "currency": "CAD"}]"#),
        ],
        code: Some("invalid_request"),
    },
    Upload {
        mc: &["--description", LONG, "--amount", "1.00001:CAD"],
        form: &[
            ("description", LONG),
            ("amounts", r#"[{"amount": "1.00001", "currency": "CAD"}]"#),
        ],
        code: Some("invalid_request"),
    },
    Upload {
        mc: &[
            "--description",
            "A statement.",
            "--doc-type",
            "statement",
            "--amount",
            "12,50:CAD:total",
            "--amount",
            "3",
        ],
        form: &[
            ("description", "A statement."),
            ("doc_type", "statement"),
            (
                "amounts",
                r#"[{"label": "total", "amount": "12,50", "currency": "CAD"}, {"amount": "3"}]"#,
            ),
        ],
        code: Some("invalid_amount"),
    },
    Upload {
        mc: &[
            "--description",
            " ",
            "--doc-type",
            "bill",
            "--amount",
            "1.00001:CAD",
        ],
        form: &[
            ("description", " "),
            ("doc_type", "bill"),
            ("amounts", r#"[{"amount": "1.00001", "currency": "CAD"}]"#),
        ],
        code: Some("description_required"),
    },
    Upload {
        mc: &[
            "--description",
            "A bill.",
            "--doc-type",
            "bill",
            "--amount",
            "1.00001:CAD",
        ],
        form: &[
            ("description", "A bill."),
            ("doc_type", "bill"),
            ("amounts", r#"[{"amount": "1.00001", "currency": "CAD"}]"#),
        ],
        code: Some("invalid_amount"),
    },
];

#[sqlx::test(migrator = "mission_control::db::MIGRATOR")]
async fn uploads_get_the_same_verdict_from_mc_and_the_server(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let token = api.writer().await?;
    let home = tempfile::tempdir()?;
    for (n, case) in UPLOADS.iter().enumerate() {
        // Fresh bytes per case: no request may hit the duplicate exemption.
        let bytes = format!("%PDF-1.4 parity case {n}");
        let path = home.path().join(format!("case-{n}.pdf"));
        std::fs::write(&path, &bytes)?;
        let path = path.to_str().context("temp path is not UTF-8")?;

        let mut args = vec!["upload".to_owned(), path.to_owned()];
        args.extend(case.mc.iter().map(|arg| expand(arg)));
        let out = Mc::new(home.path())
            .env("MC_ENDPOINT", DEAD)
            .env("MC_TOKEN", TOKEN)
            .run(&args)
            .await?;
        let form: Vec<(&str, String)> = case.form.iter().map(|(k, v)| (*k, expand(v))).collect();
        let form: Vec<(&str, &str)> = form.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let reply = api
            .post_form(
                Some(&token),
                "/api/v1/documents",
                test_support::multipart(&form, Some(("case.pdf", bytes.as_bytes()))),
            )
            .await?;

        match case.code {
            Some(code) => {
                assert_eq!(reply.status, 400, "case {n} {:?}", case.form);
                assert_eq!(reply.error_code()?, code, "case {n} {:?}", case.form);
                let message = reply.json()?["error"]["message"]
                    .as_str()
                    .context("no error.message")?
                    .to_owned();
                // mc's first line is the server's code and message, word
                // for word (mc's own hints may follow it).
                out.assert_code(2);
                assert_eq!(
                    out.stderr.lines().next(),
                    Some(format!("mc: {code}: {message}").as_str()),
                    "case {n} {:?}: {}",
                    case.mc,
                    out.stderr
                );
            }
            None => {
                // mc found nothing wrong and tried the (dead) server.
                out.assert_code(4);
                assert!(
                    reply.status.is_success(),
                    "case {n} {:?}: {} {}",
                    case.form,
                    reply.status,
                    String::from_utf8_lossy(&reply.bytes)
                );
            }
        }
    }
    Ok(())
}

/// A record batch and the code both must answer with (`None`: mc sends
/// it and the server accepts it).
fn records() -> Vec<(Value, Option<&'static str>)> {
    let record = |extra: Value| {
        let mut record = json!({"kind": "transaction", "external_id": "p1",
                                "occurred_on": "2026-03-01"});
        if let (Some(record), Some(extra)) = (record.as_object_mut(), extra.as_object()) {
            record.extend(extra.clone());
        }
        record
    };
    vec![
        (record(json!({"amount": "-12.50", "currency": "cad"})), None),
        (record(json!({"amount": -12.5, "currency": "CAD"})), None),
        (
            record(json!({"kind": "usage", "data": {"kwh": "412.5"}})),
            None,
        ),
        (record(json!({})), Some("amounts_required")),
        (
            record(json!({"kind": " tax_room ", "currency": "CAD"})),
            Some("amounts_required"),
        ),
        (
            record(json!({"amount": "12,50", "currency": "CAD"})),
            Some("invalid_amount"),
        ),
        (
            record(json!({"amount": 1.00001, "currency": "CAD"})),
            Some("invalid_amount"),
        ),
        (
            record(json!({"amount": "1", "currency": "dollars"})),
            Some("invalid_currency"),
        ),
        (
            record(json!({"amount": "1", "currency": " "})),
            Some("invalid_currency"),
        ),
        (
            record(json!({"kind": "usage", "currency": "kilowatt"})),
            Some("invalid_currency"),
        ),
    ]
}

#[sqlx::test(migrator = "mission_control::db::MIGRATOR")]
async fn records_get_the_same_verdict_from_mc_and_the_server(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let token = api.writer().await?;
    let home = tempfile::tempdir()?;
    for (record, code) in records() {
        let batch = json!({ "records": [record] });
        let out = Mc::new(home.path())
            .env("MC_ENDPOINT", DEAD)
            .env("MC_TOKEN", TOKEN)
            .stdin(batch.to_string())
            .run(["records", "add"])
            .await?;
        let reply = api
            .send_json("POST", Some(&token), "/api/v1/records", &batch)
            .await?;
        match code {
            Some(code) => {
                out.assert_code(2);
                assert!(
                    out.stderr.starts_with(&format!("mc: {code}: records[0]: ")),
                    "{batch}: {}",
                    out.stderr
                );
                assert_eq!(reply.status, 400, "{batch}");
                assert_eq!(reply.error_code()?, code, "{batch}");
            }
            None => {
                out.assert_code(4);
                assert!(reply.status.is_success(), "{batch}: {}", reply.status);
            }
        }
    }
    Ok(())
}

/// Below HTTP: the server's own check and mc's path through the shared
/// rules give the same code and message for the same document.
#[test]
fn the_servers_check_and_the_shared_rules_agree() -> anyhow::Result<()> {
    type Case = (
        &'static str,
        Option<&'static str>,
        Vec<(Option<&'static str>, &'static str)>,
    );
    let cases: Vec<(Case, Option<&str>)> = vec![
        (("A note.", None, vec![]), None),
        ((" ", None, vec![]), Some("description_required")),
        (("A bill.", Some("Bill"), vec![]), Some("amounts_required")),
        (("A bill.", Some("bill"), vec![(None, "1")]), None),
        (
            (
                "A statement.",
                Some("statement"),
                vec![(Some("total"), "5")],
            ),
            Some("amounts_required"),
        ),
        (
            (
                "A statement.",
                Some("statement"),
                vec![(Some("  CLOSING  "), "5")],
            ),
            None,
        ),
        (
            ("A note.", None, vec![(None, "1.00000")]),
            Some("invalid_amount"),
        ),
        (
            ("A note.", None, vec![(None, "9999999999999999")]),
            Some("invalid_amount"),
        ),
    ];
    for ((description, doc_type, amounts), expected) in cases {
        let metadata = Metadata {
            doc_type: doc_type.map(str::to_owned),
            amounts: amounts
                .iter()
                .map(|(label, amount)| Amount {
                    label: label.map(str::to_owned),
                    amount: (*amount).to_owned(),
                    currency: Some("CAD".to_owned()),
                })
                .collect(),
            ..Metadata::default()
        };
        let server = check_new_document(&Description::parse(description), &metadata)
            .err()
            .map(|rejection| (rejection.code().as_str(), rejection.to_string()));

        let amounts: Vec<mc_rules::NewAmount> = amounts
            .iter()
            .map(|(label, amount)| mc_rules::NewAmount {
                label: *label,
                amount,
                currency: Some("CAD"),
            })
            .collect();
        let problems = mc_rules::check_new_document(Some(description), doc_type, &amounts);
        let shared = problems
            .first()
            .map(|first| (first.code().as_str(), mc_rules::message(&problems)));
        assert_eq!(
            shared, server,
            "shared: {description:?} {doc_type:?} {amounts:?}"
        );
        let server = server.map(|(code, _)| code);
        assert_eq!(
            server, expected,
            "server: {description:?} {doc_type:?} {amounts:?}"
        );
    }
    Ok(())
}
