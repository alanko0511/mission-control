# Extraction and library research

Findings from reading each crate's published source (`~/.cargo/registry`)
and its docs. Only APIs seen in that source are listed here. "Used now"
means the crate is already in `Cargo.toml`; the rest are planned for later
phases. Re-check this file when bumping versions.

| crate | version checked | licence | MSRV | used now |
|---|---|---|---|---|
| `anydoc` | 0.2.5 | MIT | 1.88 | yes (extraction) |
| `oar-ocr` | 0.11.2 | Apache-2.0 | **1.95** | yes (OCR) |
| `ort` | 2.0.0-rc.15 | MIT OR Apache-2.0 | | yes (pinned by oar-ocr; features only) |
| `hayro` | 0.9.0 | MIT OR Apache-2.0 | 1.92 | yes (PDF rendering for OCR) |
| `rmcp` | 3.13.0 | Apache-2.0 | 1.88 | no (MCP phase) |
| `axum` | 0.8.9 | MIT | 1.80 | yes |
| `sqlx` | 0.9.1 | MIT OR Apache-2.0 | 1.94 | yes |
| `meilisearch-sdk` | 0.33.0 | MIT | not declared | yes |
| `askama` | 0.16.1 | MIT OR Apache-2.0 | 1.88 | no (UI phase) |
| `mail-parser` | 0.11.9 | Apache-2.0 OR MIT | not declared | yes (email) |

The crate's `rust-version` is 1.95, set by `oar-ocr`.

## Extraction pipeline

Code: `src/extract/` (`Extractor` trait, `LocalExtractor`, `ocr.rs`,
`pdf.rs`, `email.rs`). Called by `src/ingest.rs` inside `spawn_blocking`, at most two
extractions at a time.

```
bytes + filename ──► FileKind::detect (magic bytes, then extension)
   │
   ├─ Image (JPEG/PNG/TIFF) ───────────────► OCR the image            → method = ocr
   ├─ Email (.eml or a mail header block) ─► mail-parser               → method = email
   ├─ Document(format) ─► anydoc::to_markdown_bytes
   │       ├─ Ok(markdown)                                             → method = anydoc
   │       ├─ PDF + Err(NeedsOcr | Unsupported "no extractable text")
   │       │        └─► hayro renders every page ─► OCR page by page   → method = ocr
   │       ├─ Err(Unsupported)                                         → status = unsupported
   │       └─ Err(Encrypted | Malformed | ...)                         → status = failed
   └─ Unknown ─────────────────────────────────────────────────────────► status = unsupported
```

- **Whole-document OCR.** When a PDF returns `NeedsOcr` (even for one page)
  every page is OCR'd (owner decision: keep it simple). OCR output is one
  section per page, each starting with `<!-- page N -->`.
- **PDFs with no text layer at all** come back from anydoc as
  `Unsupported("PDF has no extractable text ...")` rather than `NeedsOcr`
  (seen with an image-only page whose classification is `ImageBased`), so
  that case also goes to OCR.
- Failures never fail the upload: the document is stored with
  `extraction_status` `failed` or `unsupported` and the reason in
  `extraction_error`.
- **Detection order** (`FileKind::detect`): image magic bytes, then
  anydoc's magic bytes (PDF, office formats, RTF, ...), then email, then
  anydoc's extension list (CSV, ...). So a PDF named `x.eml` stays a PDF.
- Tests: `tests/common/pdf.rs` builds tiny PDFs in code (a Helvetica text
  page, a vector box, an image-only "scan"), so no real documents are
  committed. anydoc runs for real in unit tests and in
  `tests/ingest.rs::anydoc_end_to_end`; OCR is faked.

## Email messages (.eml)

Stored with `mime = message/rfc822` and extracted with
`extraction_method = 'email'` (`src/extract/email.rs`).

**Detection.** A file is an email if its name ends in `.eml` (any case),
or if its content starts with an RFC 5322 header block: only
`Name: value` lines (field names of printable ASCII, folded continuation
lines allowed), ended by a blank line (CRLF or LF) within the first 64 KiB,
with at least two distinct well-known mail headers (`From`, `To`, `Cc`,
`Subject`, `Date`, `Received`, `Message-ID`, `MIME-Version`,
`Return-Path`, `Content-Type`, ...), one of which a plain note would not
have (`From`, `Received`, `Message-ID`, `MIME-Version`, `Return-Path`,
`Delivered-To`, `DKIM-Signature`). A note starting with `Subject: ...`
alone, or `Note:`/`Todo:` lines, is not an email. Known magic bytes win
(see the detection order above). A file named `.eml` that does not start
with a header line fails extraction with `not an email: no header fields`.

**Text.** mail-parser decodes the MIME structure, RFC 2047 encoded words,
charsets (`full_encoding`: legacy charsets too) and quoted-printable or
base64 bodies. The Markdown is:

```markdown
# <Subject, or "(no subject)">

- From: Name <address>
- To: ...
- Cc: ...
- Date: Tue, 31 Mar 2026 08:00:00 -0400

<text/plain body parts, or the HTML body converted to text if there is no
text/plain part (head, style and script dropped, entities decoded)>

## Attachments

- statement.pdf
- (unnamed image/png)
```

Lines without a value are left out. Attachments are listed by name only:
their content is not extracted (an attached PDF is not searchable; upload
it separately if it should be). Version 0.11 is used because mail-parser
1.x needs Rust 1.98 and the image builds with 1.95.

## Re-extracting stored documents

`mission-control reextract --id N` (host-only, see
[deployment.md](deployment.md#admin-commands)) reads the stored original,
detects its type again and re-runs extraction, then replaces `mime`,
`markdown` and the `extraction_*` columns and re-indexes the document.
Title, tags, amounts and the other metadata are kept. Use it after an
extractor improvement, for example for emails stored before email support
(`application/octet-stream`, `unsupported`) or for scans after setting up
OCR models. A failed extraction is stored like at ingest (status `failed`
or `unsupported`, the reason in `extraction_error`, no text) and printed;
the command still exits 0. Unknown id or a missing original: exit 1,
nothing changes. Postgres updated but the index not: exit 4, run
`reindex`.

## anydoc 0.2.5 (firecrawl/anydoc)

API (`src/lib.rs`, `src/error.rs`):

```rust
pub fn to_markdown(path: impl AsRef<Path>) -> Result<String, ConvertError>;
pub fn to_markdown_bytes(bytes: &[u8], format: impl Into<Option<Format>>) -> Result<String, ConvertError>;
pub fn to_document(bytes: &[u8], format: impl Into<Option<Format>>) -> Result<model::Document, ConvertError>; // not for PDF

pub enum Format { Doc, Docx, Odt, Pdf, Ppt, Pptx, Rtf, Epub, Excel, Ods, Odp, Csv }
impl Format {
    pub fn from_bytes(bytes: &[u8]) -> Option<Format>;   // signature sniffing; CSV is never detected
    pub fn from_extension(ext: &str) -> Option<Format>;  // "docx", "xlsm", "csv", ...
    pub fn from_path(path: &Path) -> Option<Format>;
}

#[non_exhaustive]
pub enum ConvertError {
    Unsupported(String),
    NeedsOcr { pages: Vec<u32> /* 1-indexed */, page_count: u32 },
    Malformed { part: Option<String>, detail: String },
    Encrypted,
    ResourceLimit { limit: &'static str, detail: String },
    MissingPart { part: String },
    Io(std::io::Error),
}
impl ConvertError { pub fn code(&self) -> &'static str } // "needsOcr", "encrypted", ...
```

Used as `Format::from_bytes(&bytes).or_else(|| Format::from_extension(ext))`,
then `to_markdown_bytes(&bytes, format)`. `Format` is exhaustive;
`ConvertError` is `#[non_exhaustive]`, hence a catch-all arm. anydoc logs
recoveries through the `log` facade.

### How we guarantee anydoc stays local

- The **Rust crate has no OCR option and no Cargo features at all**. Its
  README says so: "The Rust crate has no `ocr` option and never makes network
  calls." The hosted Firecrawl Parse OCR (`--ocr hosted`, `ocr: 'hosted'`,
  `FIRECRAWL_API_KEY`) exists only in the CLI, Node and Python bindings,
  which this project does not use.
- Its dependency tree has no network code (direct dependencies: `cfb`,
  `csv`, `encoding_rs`, `flate2`, `log`, `pdf-inspector` without features,
  `quick-xml`, `zip`).
- The whole build has no `ureq` at all (`cargo tree -e normal,build -i ureq`
  finds nothing); the only HTTP client is `reqwest`, used by
  `meilisearch-sdk`. A CI guard for this is planned with the CI phase.

## oar-ocr 0.11.2 (PaddleOCR models through ONNX Runtime)

API used (`src/oarocr/ocr.rs`, `src/oarocr/result.rs`):

```rust
use oar_ocr::oarocr::{OAROCRBuilder, OAROCR};

let ocr: OAROCR = OAROCRBuilder::new(det_model, rec_model, dict_path) // impl Into<ModelSource>, impl Into<ModelSource>, impl Into<PathBuf>
    .build()?;                                                         // Result<OAROCR, OCRError>
let pages = ocr.predict_with_rows(vec![image::RgbImage])?;            // Vec<OAROCRPageWithRows { page, row_ids }>
let text = pages[0].page.text_by_rows(&pages[0].row_ids)?;            // spaces within a row, newlines between rows
```

### Cargo features: no download at build time or run time

```toml
oar-ocr = { version = "0.11.2", default-features = false, features = ["simd"] }
ort = { version = "=2.0.0-rc.15", default-features = false, features = ["std", "load-dynamic"] }
```

- oar-ocr's default `download-binaries` makes the `ort-sys` **build
  script** download an ONNX Runtime build. It is off, so `cargo build`
  needs nothing but crates.io.
- `ort` is a direct dependency only to turn on **`load-dynamic`** (Cargo
  unifies features with oar-ocr's own `ort` dependency): ONNX Runtime is
  a shared library loaded at run time. The binary starts without it.
- `auto-download` (runtime model download from ModelScope) is never
  enabled. Model files come from `OCR_MODELS_DIR`.
- Execution providers (`cuda`, `coreml`, ...) are off: CPU only.

### Lazy initialization and errors

`OarOcr` (`src/extract/ocr.rs`) loads nothing at startup. The first page
that needs OCR:

1. no `OCR_MODELS_DIR` → `OCR models not configured (set OCR_MODELS_DIR)`;
2. any model file missing → `OCR is unavailable: model files not found: ...`;
3. `ort::init_from(ORT_DYLIB_PATH or "libonnxruntime.so")` loads the
   library explicitly. Without this call, `ort` loads it lazily and
   **panics** if it is missing; with it, a missing or too old library is
   an error (`cannot load ONNX Runtime (set ORT_DYLIB_PATH)`).
4. `OAROCRBuilder::new(...).build()`.

The result (engine or error) is cached for the life of the process: fixing
the configuration needs a restart. ort 2.0.0-rc.15 needs **ONNX Runtime
1.17 or newer** (`ORT_API_VERSION` 17; it rejects older libraries at load).

### Models and language

Files expected in `OCR_MODELS_DIR`, named as in oar-ocr's model registry so
they can be fetched under these names. The Docker image bundles both sets
(see [deployment.md](deployment.md#the-image) for the pinned sources and
checksums):

| `OCR_LANGUAGE` | detection | recognition | dictionary |
|---|---|---|---|
| `en` (default) | `pp-ocrv5_mobile_det.onnx` | `en_pp-ocrv5_mobile_rec.onnx` | `ppocrv5_en_dict.txt` |
| `latin` | `pp-ocrv5_mobile_det.onnx` | `latin_pp-ocrv5_mobile_rec.onnx` | `ppocrv5_latin_dict.txt` |

Orientation and rectification models are not used yet.

## hayro 0.9.0 (PDF rendering for OCR)

Pure Rust, MIT OR Apache-2.0, default features `embed-fonts` and
`embed-cmaps` (the 14 standard fonts and CMaps are compiled in, so
unembedded Helvetica renders). It is what oar-ocr's own examples use.

```rust
let pdf = hayro::hayro_syntax::Pdf::new(Arc::new(bytes.to_vec()))?;  // Err(LoadPdfError::{Decryption, Invalid})
let cache = hayro::RenderCache::new();
for page in pdf.pages().iter() {
    let pixmap = hayro::render(page, &cache, &InterpreterSettings::default(),
        &RenderSettings::default(),
        &PixmapSettings { x_scale: 2.0, y_scale: 2.0, bg_color: WHITE });
    // pixmap.data_as_u8_slice() is RGBA8; width()/height() are u16
}
```

Evaluation: in `src/extract/pdf.rs` tests it renders vector fills, images
and text at the expected size (200 x 100 pt at 2x is 400 x 200 px) with an
opaque white background (the default background is transparent, which
OCR would see as black). Pages are rendered at 144 dpi, scaled down so no
side exceeds 8000 px (hayro sizes pixmaps with `u16`), one page at a
time to bound memory. Not yet checked: rendering quality on real-world
scans with JBIG2/JPEG2000 images (hayro has decoders for both).

### Gaps

1. Multi-page TIFFs: the `image` crate decodes only the first page.
2. No per-page merging: a PDF with one scanned page is OCR'd entirely,
   also the pages that had a good text layer.
3. The regular tests cover the OCR path with a fake `Ocr` and the error
   paths above. Real OCR is the ignored test `real_ocr_reads_a_rendered_page`
   (`OCR_MODELS_DIR=... ORT_DYLIB_PATH=... cargo test --lib -- --ignored
   real_ocr`); it passes on x86_64 Linux with ONNX Runtime 1.31.1 and the
   models the image bundles, for both `en` and `latin`. The arm64 image
   uses the same versions but has not been run here.
4. Extraction runs inside the upload request; long OCR jobs make the
   request slow. A background queue (the `ingestion_jobs.queued` state)
   can come later.

## rmcp 3.13.0 (official MCP Rust SDK)

- Feature: `rmcp = { version = "3.13", features = ["transport-streamable-http-server"] }`
  (the defaults add `server`, `macros`, `schemars`). Add `schemars = "1"`.
- Server over HTTP: `rmcp::transport::streamable_http_server::{StreamableHttpService, StreamableHttpServerConfig}`
  and `session::local::LocalSessionManager` (or `session::never::NeverSessionManager` for stateless).
  `StreamableHttpService::new(|| Ok(handler.clone()), Arc::new(LocalSessionManager::default()), config)`
  implements `tower::Service` with `Error = Infallible`, so it mounts with
  `Router::nest_service("/mcp", service)`.
- **`StreamableHttpServerConfig::allowed_hosts` defaults to
  `localhost`, `127.0.0.1`, `::1`** (DNS-rebinding protection on the `Host`
  header). A private-network deployment has to set it with
  `.with_allowed_hosts([...])`, from a planned `MCP_ALLOWED_HOSTS` setting.
- Other defaults: `legacy_session_mode: true` (the old `stateful_mode`
  name), a 4 MiB request body limit (`with_max_request_body_bytes`), which
  `upload_document` (base64) will need raised to match `MAX_UPLOAD_BYTES`.
- Tools: `#[tool_router] impl S { #[tool(description = "...")] async fn search(&self, Parameters(req): Parameters<SearchRequest>) -> Result<Json<T>, ErrorData> }`
  together with `#[tool_handler] impl ServerHandler for S { fn get_info(&self) -> ServerConfig { ... } }`.
  The parameter type must implement `Deserialize + schemars::JsonSchema`.
- Renames to watch for in older examples: `ServerInfo` → `ServerConfig`,
  `Content` → `ContentBlock`, and `call_tool` returns `CallToolResponse`.
- **Auth:** rmcp has no built-in check for server-side bearer tokens. Plan:
  an axum `middleware::from_fn` in front of `/mcp` validates the token
  against `api_tokens` and inserts the bot identity and scopes into the
  request extensions. Tools read it from
  `RequestContext<RoleServer>.extensions.get::<http::request::Parts>()`
  → `parts.extensions`.

## sqlx 0.9.1

- Features used: `default-features = false`, `runtime-tokio`,
  `tls-rustls-ring-webpki`, `postgres`, `macros`, `migrate`, `json`,
  `chrono`. `numeric` amounts are read as `float8` for the search index
  only; a decimal type comes with `add_records`.
- `static MIGRATOR: Migrator = sqlx::migrate!();` embeds `./migrations`.
  `MIGRATOR.run(&pool)` takes an advisory lock, so concurrent runs are safe.
  `build.rs` tells cargo to rebuild when migrations change.
- Queries are runtime-checked (`sqlx::query`, `query_as`, `query_scalar`),
  so building needs no database or `.sqlx` offline data.
- **0.9 change:** `query()` takes `impl SqlSafeStr`. `&'static str` works as
  is; a `String` built at runtime must be wrapped in
  `sqlx::AssertSqlSafe(..)`. That matters for the `query` MCP tool, which
  will run caller SQL only inside `SET TRANSACTION READ ONLY` with a
  `statement_timeout`.
- Tests use `#[sqlx::test]`: a fresh database per test, created through
  `DATABASE_URL`, with migrations applied.

## meilisearch-sdk 0.33.0

- Features: `default-features = false, features = ["reqwest", "tls", "jwt_rust_crypto"]`.
  `tls` is reqwest with rustls. The default `jwt_aws_lc_rs` would build
  aws-lc (C/cmake), so we use the pure-Rust JWT backend.
  `jsonwebtoken` is always a dependency (tenant tokens).
- Used (`src/search/meili.rs`): `Client::new(url, Option<key>)`,
  `client.is_healthy()`, `client.create_index(uid, Some("id"))`,
  `index.set_settings(&Settings::new().with_searchable_attributes(..)
  .with_filterable_attributes(..).with_sortable_attributes(..))`,
  `index.add_or_replace(&entries, Some("id"))`,
  `index.delete_all_documents()`, and
  `task_info.wait_for_completion(&client, Some(interval), Some(timeout))`.
  **The default timeout is 5 s**, so we pass 300 s, and a failed task still
  returns `Ok(Task::Failed)`, which we turn into an error.
- Meilisearch range filters and sorting need numbers, so dates are
  indexed twice: `doc_date` (`YYYY-MM-DD`, display) and `doc_date_ts`
  (Unix seconds, filter/sort); likewise `occurred_on_ts`.
- Later (MCP `search`): `index.search().with_query(q).with_filter(f).with_limit(n).execute::<T>()`
  (used in the ignored `tests/meili.rs`).

## askama 0.16.1 and axum 0.8.9

- askama: `#[derive(Template)] #[template(path = "page.html")]`, with
  templates in `templates/`. `.html` files are HTML-escaped by default.
  For axum integration we add `askama_web = { version = "0.16", features = ["axum-0.8"] }`
  and `#[derive(Template, WebTemplate)]`; the alternative is
  `Html(t.render()?)`.
- axum 0.8: path captures use `/{id}`; the old `/:id` panics.
  `DefaultBodyLimit::max(n)` (default 2 MB) is set from `MAX_UPLOAD_BYTES`.
  `Multipart` needs the `multipart` feature.
  `axum::serve(listener, router).with_graceful_shutdown(signal)`.

## Decisions (from the owner) and open questions

- Partly scanned PDFs: OCR the whole document. Image uploads (JPEG, PNG,
  TIFF) are accepted and OCR'd. English models, with `OCR_LANGUAGE=latin`
  as a cheap alternative. hayro is used for rendering.
- The Docker image bundles the official ONNX Runtime 1.31.1 CPU build
  (the version `ort` 2.0.0-rc.15 targets) and the PP-OCRv5 mobile models
  (`en` and `latin`) from oar-ocr's `v0.3.0` release, all checksum-verified.
- Open: whether PP-OCRv6 or larger models are worth their CPU cost on the
  app host.
