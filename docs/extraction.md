# Extraction and library research

Findings from reading each crate's published source (`~/.cargo/registry`)
and its docs. Only APIs seen in that source are listed here. "Used now"
means the crate is already in `Cargo.toml`; the rest are planned for later
phases. Re-check this file when bumping versions.

| crate | version checked | licence | MSRV | used now |
|---|---|---|---|---|
| `anydoc` | 0.2.5 | MIT | 1.88 | no (extraction phase) |
| `oar-ocr` | 0.11.2 | Apache-2.0 | **1.95** | no (extraction phase) |
| `rmcp` | 3.13.0 | Apache-2.0 | 1.88 | no (MCP phase) |
| `axum` | 0.8.9 | MIT | 1.80 | yes |
| `sqlx` | 0.9.1 | MIT OR Apache-2.0 | **1.94** | yes |
| `meilisearch-sdk` | 0.33.0 | MIT | not declared | yes (health check only) |
| `askama` | 0.16.1 | MIT OR Apache-2.0 | 1.88 | no (UI phase) |

The crate's `rust-version` is currently 1.94 (sqlx). It goes up to 1.95 when
`oar-ocr` is added.

## Extraction pipeline (planned)

```
upload bytes ──► anydoc::to_markdown_bytes ──► Ok(markdown)          → method = anydoc
                         │
                         ├─ Err(NeedsOcr { pages, page_count })      → rasterize PDF pages
                         │                                             → oar-ocr → method = ocr
                         ├─ Err(Unsupported) for image uploads       → oar-ocr directly (open question)
                         └─ Err(other)                               → status = failed / unsupported
```

Extraction sits behind an `Extractor` trait, so tests can use a fake and a
gap in either crate stays in one module. Both crates are synchronous and
CPU-bound, so they run in `tokio::task::spawn_blocking`.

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

We will call it like this: `Format::from_bytes(&bytes).or_else(|| Format::from_extension(ext))`,
then `to_markdown_bytes(&bytes, format)`. The extension fallback is needed for CSV.
`ConvertError` is `#[non_exhaustive]`, so matches need a catch-all arm.
anydoc logs recoveries through the `log` facade; `tracing-subscriber`'s
`tracing-log` bridge picks them up.

### How we guarantee anydoc stays local

- The **Rust crate has no OCR option and no Cargo features at all**. Its
  README says so: "The Rust crate has no `ocr` option and never makes network
  calls." The hosted Firecrawl Parse OCR (`--ocr hosted`, `ocr: 'hosted'`,
  `FIRECRAWL_API_KEY`) exists only in the CLI, Node and Python bindings,
  which this project does not use.
- Its dependency tree has no network code. Running
  `cargo tree -e normal` on a crate that depends only on `anydoc 0.2.5`
  turns up no `reqwest`, `hyper`, `ureq`, `curl` or other HTTP or TLS crate.
  The direct dependencies are `cfb`, `csv`, `encoding_rs`, `flate2`, `log`,
  `pdf-inspector` (default features empty; its only optional feature is
  `pyo3`), `quick-xml` and `zip`.
- Planned CI guard for when anydoc is added: fail the build if
  `cargo tree -p anydoc -e normal` ever shows an HTTP client.

### Gaps

1. **`NeedsOcr` returns nothing for the document.** It lists the affected
   pages, but you get no Markdown for the pages that did have a text layer.
   Simplest fix: OCR every page of a PDF that returns `NeedsOcr`. Better
   (open question): take text pages from `pdf-inspector` (anydoc's own
   dependency) and OCR only the listed pages.
2. **No image formats.** A JPEG or PNG scan returns `Unsupported`, so image
   uploads have to go straight to OCR.

## oar-ocr 0.11.2 (PaddleOCR models through ONNX Runtime)

API (`src/lib.rs`, `src/oarocr/ocr.rs`, `src/oarocr/result.rs`):

```rust
use oar_ocr::oarocr::{OAROCRBuilder, OAROCR, OAROCRResult};
use oar_ocr::utils::load_image;

let ocr: OAROCR = OAROCRBuilder::new(det_model, rec_model, dict_path) // impl Into<ModelSource> (path or bytes), impl Into<PathBuf>
    .with_document_image_orientation_classification(doc_orient_model)  // optional
    .with_text_line_orientation_classification(line_orient_model)      // optional
    .build()?;                                                         // Result<OAROCR, OCRError>
// Preset alternative: OAROCRBuilder::pp_ocrv6(PpOcrV6Size::Small); without
// `auto-download` the model names resolve as local paths.

let pages: Vec<OAROCRResult> = ocr.predict(vec![image::RgbImage, ...])?;
// Or predict_with_rows(images) -> Vec<OAROCRPageWithRows { page, row_ids }>;
// then page.text_by_rows(&row_ids) gives text joined in reading order
// (spaces within a row, newlines between rows). That is what we will store.
// OAROCRResult { text_regions: Vec<TextRegion>, orientation_angle, .. }; all_text(), concatenated_text(sep)
```

Cargo features (oar-ocr forwards them to `oar-ocr-core`):

| feature | default | effect | our choice |
|---|---|---|---|
| `download-binaries` | yes | the `ort-sys` **build script** downloads an ONNX Runtime build (`ureq` is a build-dependency). No network at runtime. | keep for local dev; the Docker build may use `ORT_LIB_LOCATION` with `default-features = false` instead (decide in the packaging phase) |
| `simd` | yes | SIMD preprocessing | keep |
| `auto-download` | no | **runtime** model download from ModelScope (`ureq`, `dirs`) | **never enable**: documents stay local and model files come from a configured directory |
| `cuda`, `coreml`, `directml`, `openvino`, `tensorrt`, `webgpu` | no | execution providers | off (CPU) |

### Gaps

1. **oar-ocr reads images, not PDFs.** Scanned PDF pages need rasterizing
   first. oar-ocr's own examples use `hayro`, a pure-Rust PDF renderer that
   is one of its dev-dependencies. We have not evaluated it yet; check its
   version, licence and output quality before adopting it.
2. **Models are not bundled.** You need a detection model, a recognition
   model and a character dictionary, plus optional orientation models.
   Planned: an `OCR_MODEL_DIR` setting. The Dockerfile either copies the
   models in at build time or mounts them as a volume, and the image build
   must still succeed if the models cannot be downloaded (packaging phase).
3. If the models are missing at startup, OCR is marked unavailable and
   documents that need it are saved with `extraction_status = 'failed'` and
   a clear error, instead of crashing the server.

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
  `tls-rustls-ring-webpki`, `postgres`, `macros`, `migrate`. Later phases add
  `json`, `chrono` (or `time`) and a decimal type for `numeric` amounts.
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
- Used now: `Client::new(url, Option<key>) -> Result<Client, Error>` and
  `client.is_healthy().await` (for `/readyz`).
- Later: `client.index(uid)`; `add_or_replace(&docs, Some("id"))`;
  `delete_document(id)`; `set_filterable_attributes` and
  `set_sortable_attributes`; `index.search().with_query(q).with_filter(f).with_limit(n).execute::<T>()`;
  `task.wait_for_completion(&client, None, timeout)`. **The default timeout
  is 5 s**, so a reindex has to pass a longer one, and a failed task still
  returns `Ok(Task::Failed)`.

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

## Open questions

- Should partial-`NeedsOcr` PDFs get per-page merging (pdf-inspector text
  plus OCR pages), or is OCRing the whole document good enough?
- Should image uploads (JPEG/PNG/TIFF scans) be accepted and OCR'd?
- Which OCR models (PP-OCRv5 or v6, which size), and which scripts or
  languages need recognition dictionaries?
- Is `hayro` good enough for rasterizing scans, or do we need another
  renderer (pdfium bindings are a C dependency)?
