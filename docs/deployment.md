# Deployment

mission-control runs as three containers on one **app host**: the app,
Postgres 17 and Meilisearch. The originals live on a **documents share**
on the **storage host / NAS**, mounted over SMB by Docker. CI builds the
image, pushes it to GHCR and asks the app host over SSH (through a
private network such as a tailnet) to deploy it. The app host never
builds and never sees the GitHub credentials.

All names and addresses below are placeholders (`app-host.example.com`,
`nas.example.com`, `100.x.y.z`, `deploy`, `/srv/mission-control`, ...).
Use your own.

```
push to main
  └─► pipeline.yml       (each stage only after the previous ones passed)
        rust, config     (CI: fmt, clippy, build, tests; config checks)
        build            (native arm64 runner → ghcr.io/<owner>/<repo>:<sha> and :main)
        deploy           (environment "production")
          ├─ join the private network (Tailscale OAuth client, tag:ci)
          └─ ssh deploy@app-host "deploy <sha>"
                └─► forced command /usr/local/bin/deploy (deploy/deploy.sh)
                      ├─ refuse unless <sha> is 40 hex chars and on origin/main
                      ├─ git checkout <sha>          (compose.yaml of that commit)
                      ├─ docker compose pull app && up -d   (MC_IMAGE_TAG=<sha>)
                      ├─ wait for the app's health check
                      └─ unhealthy: print logs, re-up the previous commit, fail
        mc → mc-release  (beside the stages above: mc client tarballs → mc-latest prerelease)
```

## Why images come from GHCR

Building on the app host would need the Rust toolchain, several GB of
build cache and minutes of CPU on a small machine, and it would mean the
host builds whatever it is told to. Instead CI builds once, tags the image
with the commit, and the host only pulls a tag it has checked against
`origin/main`. Rolling back is starting an earlier tag; nothing is rebuilt.

## The image

`Dockerfile`, multi-stage:

- **builder**: `rust:1.95` (the crate's `rust-version`) on Debian trixie
  with [cargo-chef](https://github.com/LukeMathWalker/cargo-chef), so
  dependencies are compiled in their own cached layer. The repo is a Cargo
  workspace (the server at the root, the `mc` client in `crates/mc`), so
  `crates/` stays in the build context (cargo resolves every member), but
  the stage builds only `--bin mission-control` and the runtime stage
  copies only that binary: the image never contains `mc`.
- **ocr**: downloads the official ONNX Runtime CPU build for the target
  architecture (`TARGETARCH`: `arm64` → `aarch64`, `amd64` → `x64`) and
  the PP-OCRv5 models, and verifies every file with `sha256sum -c`:

  | file | source | pinned by |
  |---|---|---|
  | `onnxruntime-linux-{aarch64,x64}-1.31.1.tgz` | github.com/microsoft/onnxruntime releases | SHA-256 from the release's asset digests (`ORT_SHA256_ARM64`, `ORT_SHA256_AMD64`) |
  | `pp-ocrv5_mobile_det.onnx`, `en_pp-ocrv5_mobile_rec.onnx`, `ppocrv5_en_dict.txt`, `latin_pp-ocrv5_mobile_rec.onnx`, `ppocrv5_latin_dict.txt` | github.com/GreatV/oar-ocr release `v0.3.0` | SHA-256 from oar-ocr-core 0.11.2's model registry |

  ONNX Runtime 1.31 is the version `ort` 2.0.0-rc.15 is built against
  (it accepts 1.17 or newer). The same files pass the ignored end-to-end
  test: `OCR_MODELS_DIR=... ORT_DYLIB_PATH=.../libonnxruntime.so.1.31.1
  cargo test --lib -- --ignored real_ocr`.
- **runtime**: `debian:trixie-slim` with `ca-certificates`, user and group
  `app` (uid/gid 1000), the binary at `/usr/local/bin/mission-control`,
  ONNX Runtime at `/opt/onnxruntime` and the models at
  `/opt/mission-control/models`. Defaults: `BIND_ADDR=0.0.0.0:8080` (inside
  the container; the host port is bound by compose),
  `ORIGINALS_DIR=/data/share/originals`, `OCR_MODELS_DIR`, `ORT_DYLIB_PATH`.
  `HEALTHCHECK` runs `mission-control healthcheck`, a built-in `GET
  /healthz` probe (no curl in the image).

To upgrade ONNX Runtime or the models, change the `ARG`s and checksums in
the `ocr` stage (take model checksums from oar-ocr's registry, ONNX
Runtime digests from the GitHub release) and run the ignored OCR test
with the new files.

**Architectures.** CI builds `linux/arm64` only, natively on
`ubuntu-24.04-arm`, because the app host is arm64. The Dockerfile builds
`linux/amd64` too (`docker buildx build --platform linux/amd64 .`), but
building it in the same job would mean compiling the Rust code under QEMU
emulation, which takes many times longer. If you need amd64 images, add a
second job on `ubuntu-24.04` and merge both into one manifest.

## Compose

`compose.yaml` is the production stack:

- `app` runs as `1000:1000` with a read-only root filesystem, a tmpfs
  `/tmp`, all capabilities dropped and `no-new-privileges`. It waits for
  healthy Postgres and Meilisearch. Its port is published on
  `${BIND_IP:-127.0.0.1}:${MC_PORT:-8080}`: loopback unless the env file
  sets `BIND_IP` to the host's private-network address. Never 0.0.0.0.
  Its `environment` passes only variables the server reads; a setting
  removed from the server is removed from compose and `.env.example` too.
- `postgres` (17) and `meilisearch` (pinned `v1.60.1`) are **not published**
  to the host at all; only the app reaches them on the compose network.
  Use `docker compose exec postgres psql -U mission_control` for a shell.
  If you really need host access (for example a backup tool), add a
  `ports: ["127.0.0.1:5432:5432"]` entry in a separate override file on the
  host, never in `compose.yaml`.
- Secrets (`POSTGRES_PASSWORD`, `MEILI_MASTER_KEY`, `MC_SMB_*`) are
  required: compose stops with an error instead of starting without them.
- **Database migrations run when the app starts** (`sqlx::migrate!`,
  embedded in the binary); there is no separate migration step.

### The documents share

The `originals` named volume is the SMB share, mounted by Docker:

```yaml
originals:
  driver: local
  driver_opts:
    type: cifs
    device: "//${MC_SMB_HOST}/${MC_SMB_SHARE}"
    o: "addr=${MC_SMB_HOST},username=${MC_SMB_USER},password=${MC_SMB_PASS},uid=1000,gid=1000,file_mode=0660,dir_mode=0770,vers=3.0"
```

It is mounted at `/data/share` in the app. The app keeps originals in
`originals/` (created at startup) and the `db-dumps/` directory is
reserved for database dumps. Use a dedicated share user on the NAS with
access to this share only. Docker mounts the share when a container using
the volume starts; the host needs the kernel CIFS module (install
`cifs-utils`). The SMB password ends up in the volume's options (`docker
volume inspect`), readable by anyone with Docker access on the host, which
is already root-equivalent.

If you change the `MC_SMB_*` values later, remove the volume so Docker
recreates it with the new options: `docker compose -f compose.yaml
--env-file ... down && docker volume rm mission-control_originals` (this
only removes Docker's mount definition, not the files on the share).

### Database dumps

The `dump` service (profile `dump`, so `up` never starts it) writes
`db-dumps/mission_control-<UTC timestamp>.sql.gz` with `pg_dump | gzip`
and deletes dumps older than `MC_DUMP_KEEP_DAYS` (default 14). Run it
nightly from the host, for example with cron for the deploy user:

```cron
30 3 * * * cd /srv/mission-control && docker compose -f compose.yaml --env-file /etc/mission-control/host.env --profile dump run --rm dump >/dev/null
```

Restore into an empty database:

```sh
gunzip -c mission_control-20260101T033000Z.sql.gz \
  | docker compose -f compose.yaml --env-file /etc/mission-control/host.env exec -T postgres psql -U mission_control mission_control
docker compose -f compose.yaml --env-file /etc/mission-control/host.env exec app mission-control reindex
```

Meilisearch is not backed up: it is derived from Postgres and rebuilt with
`reindex`. That is also the simplest way to upgrade it: change the image
tag, remove the `mission-control_meili` volume, start, run `reindex`.

Index settings (searchable, filterable and sortable attributes) are
re-applied every time `serve` starts, so a release that changes them (for
example the document `description` attribute) needs no manual step. If
Meilisearch was unreachable when the app started, the log says so; run
`reindex` once it is up.

### Admin commands

Some maintenance is for the operator on the host only: these commands
have no HTTP route or UI action, so no bot token can run them.
Run them in the app container, against the same configuration as the
server (`DATABASE_URL`, `ORIGINALS_DIR`, `MEILI_URL`, `MEILI_MASTER_KEY`):

```sh
docker compose -f compose.yaml --env-file /etc/mission-control/host.env \
  exec app mission-control delete-document --id 42 [--force]
docker compose -f compose.yaml --env-file /etc/mission-control/host.env \
  exec app mission-control reextract --id 42
```

`reextract --id N` detects the type of a stored document again, re-runs
extraction from its original and replaces the stored type and text (title,
tags and other metadata are kept), then re-indexes it. Details in
[extraction.md](extraction.md#re-extracting-stored-documents). A missing
original or unknown id: exit 1. Updated but not re-indexed: exit 4.

`delete-document --id N [--force]` deletes a document for good:

1. In one transaction it locks the document row (so no record can be
   linked to it meanwhile), counts the records that link to it and
   refuses (exit 3) if there are any, unless `--force`. With `--force`
   the records are kept and unlinked (`document_id` set to NULL); the
   command prints how many. Then the row is deleted. `ingestion_jobs`
   rows are kept as history, with `document_id` NULL.
2. After the commit it removes the document's search entry, refreshes the
   entries of unlinked records, and deletes the original file from
   `ORIGINALS_DIR`. A file that is already missing is fine (logged); a
   `file_ref` that would point outside `ORIGINALS_DIR` is never followed.

If a step of 2 fails, the document is still deleted: the command lists
what failed and exits 4. Run `reindex` to rebuild the search index; a
file left behind is an orphan nothing refers to. Deleting the same id
again reports `no document with id N` (exit 1). Avoid re-uploading the
same file while its deletion runs: the new upload could reuse the file
that is about to be removed.

Exit codes of the admin commands:

| code | meaning |
|---|---|
| 0 | done |
| 1 | failed, nothing changed (unknown id, database unreachable, ...) |
| 2 | invalid arguments (from the argument parser) |
| 3 | refused (`delete-document`): records link to the document; check them, then use `--force` |
| 4 | done in Postgres, but the search index or file cleanup failed; run `reindex` |

### Local development

`compose.override.yaml` is loaded automatically by `docker compose` when
no `-f` is given: it builds the image from the checkout, replaces the
share with a plain `./data/share` directory (git-ignored; it must be
writable by uid 1000) and publishes the app and Meilisearch on loopback.

```sh
cp .env.example .env     # the MC_SMB_* placeholders satisfy compose; nothing mounts them
mkdir -p data/share
docker compose up --build
```

The production host always passes `-f compose.yaml`, so the override is
never used there (`deploy/deploy.sh` does this).

## Workflows

Everything runs in one workflow, **`.github/workflows/pipeline.yml`**
(`name: Pipeline`), triggered by `pull_request` and by `push` to `main`
only: no pushes on other branches, no `workflow_call`, no
`workflow_dispatch`, no `pull_request_target`, so nothing runs twice for
one trigger. Top-level `permissions: contents: read`. Stages, each only
after the previous ones passed (`needs:`):

| job | needs | pull request | push to `main` |
|---|---|---|---|
| `rust`, `config` | | yes | yes |
| `build` | `rust`, `config` | dry run: build, no login, no push | build and push to GHCR |
| `deploy` | `build` | skipped | yes |
| `mc` (matrix) | | build, upload artifacts | build, upload artifacts |
| `mc-release` | `mc` | skipped | publish the `mc-latest` prerelease |
| `e2e` | `rust`, `config` | end-to-end test, evidence comment | end-to-end test |

The jobs have no display names, so the status checks are exactly
`rust`, `config`, `build` (and `deploy`, `mc (<target>, <runner>)`,
`mc-release`, `e2e`). The `mc` jobs and `e2e` sit beside the image
stages: no stage needs them, so they never hold up or block a deploy.

- **CI**: `rust` runs `cargo fmt --all --check`, `cargo clippy
  --workspace --all-targets -- -D warnings`, `cargo build --workspace
  --locked` and `cargo test --workspace --locked` over the whole Cargo
  workspace (the server and `crates/mc`; `mc`'s tests run it against the
  server in-process) against a Postgres 17 service container, with `Swatinem/rust-cache`;
  `config` runs `scripts/check-config.sh` in strict mode (policy checks,
  `docker compose config`, actionlint, shellcheck, deploy script tests,
  the repo hygiene check and the tests-touched check, see CONTRIBUTING.md).
  Its checkout has `fetch-depth: 0` so the hygiene check can read the
  commit messages of the change and the tests-touched check can diff it
  from its merge base, both over `HYGIENE_BASE_SHA`...`HYGIENE_HEAD_SHA`. Repo hygiene inputs: the check-config step gets
  `HYGIENE_DENYLIST` (secret), `HYGIENE_PR_TITLE`, `HYGIENE_PR_BODY`,
  `HYGIENE_BASE_SHA` and `HYGIENE_HEAD_SHA` (the pull request's base and
  head, or the push's before and after) through `env:` only. No workflow
  expands `github.event.*` or `github.head_ref` inside `run:`: pull
  request text, branch names and commit messages are attacker-controlled
  and would become shell code (`scripts/check_config.py` enforces this).
  actionlint and shellcheck are release downloads pinned
  by version and SHA-256 in the `config` job's `env:` (never the runner's
  or apt's version, whose findings drift); to upgrade one, change both
  values, taking the checksum from the release's asset digest.
- **`build`** (native `ubuntu-24.04-arm` runner): on push it logs in to
  GHCR with `GITHUB_TOKEN` and pushes `:<sha>` and `:main` with OCI source
  and revision labels. On a pull request the GHCR login step is skipped
  (`if: github.event_name == 'push'`) and build-push-action runs with
  `push: false`, so the image is built and discarded. It is the only job
  with `packages: write`: `permissions:` takes no expressions (actionlint
  rejects them), so it cannot depend on the event; pull requests never log
  in or push, and fork pull requests get a read-only token anyway. Layer
  cache: GitHub Actions cache, scope `linux-arm64`. Pushes to `main` read
  and write it (`mode=max`); pull requests only read it. Cache entries
  written by a pull request are visible only to that pull request, so they
  could not poison `main` anyway. But they would count against the
  repository's cache quota and could evict `main`'s layers, which every
  build reuses.
- **`deploy`** (only on push to `main`: `if: github.event_name == 'push'
  && github.ref == 'refs/heads/main'`; environment `production`,
  `contents: read`). It joins the private network, writes the SSH key and
  known hosts to 0600 files (never echoed), and runs exactly
  `ssh <opts> "$DEPLOY_USER@$DEPLOY_HOST" "deploy $GITHUB_SHA"` with
  `StrictHostKeyChecking=yes`, `UserKnownHostsFile` and `IdentitiesOnly=yes`.
  It does not run Docker itself: the host checks health and rolls back,
  and a failed deploy fails the ssh command and so the run.
- **`mc`** (no `needs`, runs on pull requests and pushes alike,
  `contents: read`, `fail-fast: false`): builds the `mc` client natively
  with `cargo build --release --locked -p mc --target <target>` for
  `x86_64-unknown-linux-gnu` on `ubuntu-24.04` and `aarch64-apple-darwin`
  on `macos-15`, with `Swatinem/rust-cache` keyed by target. It packages
  `mc-<target>.tar.gz` (the `mc` binary at the top level) and
  `mc-<target>.tar.gz.sha256` (`shasum -a 256` format, which
  `sha256sum -c` reads too) and uploads both as the workflow artifact
  `mc-<target>` (`if-no-files-found: error`, kept 30 days).
- **`mc-release`** (needs `mc`; only on push to `main`, same `if:` as
  `deploy`): the only job with `contents: write`, and it has nothing
  else. It does not check out the repository: it downloads this run's
  `mc-*` artifacts, verifies them with `sha256sum -c`, and with the
  preinstalled `gh` CLI (`GH_TOKEN: ${{ github.token }}`, no other
  credential) creates the tag `mc-latest` or moves it to the pushed
  commit, creates or updates the **prerelease** `mc-latest`, and uploads
  the four files with `--clobber`, replacing the previous build's assets.
  Its own concurrency group `mc-release` has `cancel-in-progress: false`,
  so a publish is never cancelled halfway. A failed `mc` or `mc-release`
  job fails the run but changes nothing for the image or the deploy.
  docs/cli.md tells users how to install from the release.
- **`e2e`**: see [The e2e job](#the-e2e-job) below.

Concurrency: one group per ref
(`pipeline-${{ github.workflow }}-${{ github.ref }}`),
`cancel-in-progress` only for pull requests. A new push to
a pull request cancels its superseded run. A run on `main`, with its
deploy, is never cancelled: a newer push to `main` waits until the running
one has finished. GitHub keeps at most one waiting run per group. If a
third push arrives while one run is still waiting, the waiting run is
dropped and the newest one runs instead. The newest commit contains the
dropped one, so its image is what gets deployed
(the dropped commit gets no checks of its own).

Third-party actions are pinned by major version tag. For stronger supply
chain guarantees, pin them to full commit SHAs (with the tag in a comment)
and let Dependabot or Renovate update them; `scripts/check_config.py`
accepts both forms.

### The e2e job

`e2e` (needs `rust` and `config`; native `ubuntu-24.04-arm`; at most 30
minutes; `contents: read` and `pull-requests: write`, the only job with
the latter) starts the real app in Compose and drives it with real `mc`
commands, on pull requests and pushes alike. It is **not a required
check** for now, and nothing needs it: `build` and `deploy` never wait
for it.

1. Builds the image like `build` (same context, `linux/arm64`), but loads
   it into the runner's Docker as `mission-control:ci` (`load: true`, no
   push) and only reads the `linux-arm64` layer cache (no `cache-to`).
2. Builds `mc` natively (`cargo build --locked -p mc`) and compiles the
   ignored Meilisearch tests, with `Swatinem/rust-cache`.
3. Starts `compose.ci.yaml` (`up -d --wait`) with an env file written from
   literals. That file is standalone, not an overlay of `compose.yaml`
   (compose would still demand the SMB share's `MC_SMB_*` values): the
   same images, app hardening and app environment as `compose.yaml`
   (`scripts/check_config.py` compares them), but `pull_policy: never`
   for the local image, a tmpfs volume for the documents share, ports on
   `127.0.0.1` only, `restart: "no"`, and secrets that are obvious
   examples: empty, `ci-example-...` or `${VAR:-ci-example-...}`.
   Meilisearch is published on loopback for the ignored tests.
4. Creates two bot tokens with the admin CLI inside the app container
   (`e2e-bot` read/write, `e2e-reader` read-only), masks each with
   `::add-mask::` right away and passes them on through `GITHUB_ENV`.
5. Runs `scripts/e2e.sh` (upload, dedup, search, get, download checksum,
   describe, records, the three reports with exact totals, refusals, the
   web UI pages), `scripts/e2e-screenshots.sh` (headless Firefox, which the
   arm runner image ships, or Chrome/Chromium) and the ignored tests in
   `tests/meili.rs` against the Compose Meilisearch (their Postgres is a
   job service container, so the app's Postgres stays unpublished).
6. Always: saves the last compose log lines (tokens redacted) and runs
   `docker compose down -v`.
7. **Evidence, fail closed.** Run logs, artifacts, summaries and comments
   are public, so the evidence directory first passes the repo hygiene
   check (`check_hygiene.py --extra-path`, with `HYGIENE_DENYLIST`; see
   CONTRIBUTING.md). Only if it passes: the directory is uploaded as the
   artifact `e2e-evidence` (14 days), the tally and transcript go to the
   step summary, and on pull requests from this repository one sticky
   comment (marker `<!-- mc-e2e-evidence -->`, created or updated with
   `gh` and `github.token`) links the run and the artifact. The comment
   text is scanned again before it is posted. Fork pull requests and
   pushes get no comment; their evidence is the summary and the artifact.

Event data reaches the steps only through `env:`, as everywhere.

### Secrets

Store these as **environment secrets of `production`** (not repository
secrets), so only the deploy job can read them:

| secret | value |
|---|---|
| `TS_OAUTH_CLIENT_ID`, `TS_OAUTH_SECRET` | Tailscale OAuth client (see below) |
| `DEPLOY_HOST` | the app host's private-network name or address, e.g. `app-host.example.com` |
| `DEPLOY_USER` | the deploy user on the app host, e.g. `deploy` |
| `DEPLOY_SSH_KEY` | the private half of the deploy key (ed25519, no passphrase) |
| `DEPLOY_KNOWN_HOSTS` | `known_hosts` lines for the app host's ed25519 key, for both its name and its address |

`GITHUB_TOKEN` (automatic) pushes the image and publishes the
`mc-latest` release.

One **repository secret** (not an environment secret: the `config` job
has no environment): `HYGIENE_DENYLIST`, the private denylist of the repo
hygiene check (one regex per line; CONTRIBUTING.md). Only the `config`
job and the `e2e` job's evidence scans (the steps that run
`check_hygiene.py --extra-path`) read it, and every step that runs the
check must get it: in CI the check fails when the denylist is missing or
has no patterns (so fork pull requests, which get no secrets, fail it).

### GitHub settings

- **Environment `production`**: deployment branches limited to `main`; add
  required reviewers if you want to approve each deploy.
- **Actions → General**: workflow permissions "Read repository contents";
  do not allow Actions to create or approve pull requests; require approval
  for workflow runs from fork pull requests (at least for first-time
  contributors, better for all outside collaborators). Fork pull requests
  never receive secrets, and the `deploy` job does not run for pull requests.
- **Branch protection on `main`**: require the status checks `rust`,
  `config` and `build` (not `deploy`, which pull requests skip) and a
  review, so only reviewed code reaches the deploy job. The `mc` checks
  need not be required (the `rust` job already tests `mc`); `e2e` is not
  required yet either.
- **Tags**: `mc-release` moves the `mc-latest` tag on every push to
  `main`. If a tag ruleset protects tags, exclude `mc-latest` or allow
  GitHub Actions to update it. The job's `contents: write` is granted
  explicitly, so the read-only default workflow permission above stays.
- **The package**: after the first push, open the package settings
  (`ghcr.io/<owner>/<repo>`) and set its visibility (private is assumed
  below) and that the repository has write access.

## Tailscale

The deploy job joins the tailnet as an ephemeral node tagged `tag:ci`
using [tailscale/github-action](https://github.com/tailscale/github-action).

1. In the admin console create an **OAuth client** with the `auth_keys`
   write scope limited to the tag `tag:ci`; store its ID and secret as
   `TS_OAUTH_CLIENT_ID` and `TS_OAUTH_SECRET`.
2. In the policy file let admins own the tags and allow `tag:ci` to reach
   **only SSH on the app host**:

   ```json
   {
     "tagOwners": {
       "tag:ci": ["autogroup:admin"],
       "tag:app-host": ["autogroup:admin"]
     },
     "grants": [
       { "src": ["tag:ci"], "dst": ["tag:app-host"], "ip": ["tcp:22"] }
     ]
   }
   ```

   Tag the app host `tag:app-host` and make sure no other rule grants
   `tag:ci` anything. The app's own port is for people and bots on the
   private network, not for CI.

## App host setup

Run as root on the app host (Docker Engine with the compose plugin, git
and `cifs-utils` installed). Paths match the defaults at the top of
`deploy/deploy.sh`; change both together.

1. **Deploy user.** It needs Docker, which is root-equivalent, so the only
   thing its SSH key may do is run the deploy command.

   ```sh
   useradd --create-home --shell /bin/bash deploy
   usermod -aG docker deploy
   ```

2. **Repository checkout and state directory.** The checkout provides
   `compose.yaml` and `git` history for the "is it on main" check; the
   deploy script checks out each deployed commit (detached).

   ```sh
   git clone https://github.com/<owner>/<repo>.git /srv/mission-control
   mkdir -p /var/lib/mission-control
   chown -R deploy:deploy /srv/mission-control /var/lib/mission-control
   ```

   For a private repository give the checkout a read-only deploy key.

3. **Host env file** with the real values (never committed): start from
   the compose section of `.env.example`.

   ```sh
   install -d -m 0750 -o root -g deploy /etc/mission-control
   install -m 0640 -o root -g deploy /dev/null /etc/mission-control/host.env
   $EDITOR /etc/mission-control/host.env
   ```

   At least `POSTGRES_PASSWORD` (URL-safe, e.g. `openssl rand -hex 24`),
   `MEILI_MASTER_KEY`, `MC_SMB_HOST`, `MC_SMB_SHARE`, `MC_SMB_USER`,
   `MC_SMB_PASS`, `BIND_IP=100.x.y.z` (the host's private address),
   `PUBLIC_BASE_URL` (the address bots and people use), and optionally
   `UI_BASIC_AUTH_*` and `MC_IMAGE` (if your image path differs from the
   default).

4. **The deploy command.** Review `deploy/deploy.sh` (an example), then
   install a copy; it is not run from the checkout, so a commit cannot
   change what the host executes without you:

   ```sh
   install -m 0755 /srv/mission-control/deploy/deploy.sh /usr/local/bin/deploy
   ```

5. **GHCR pull access** (skip if the package is public). Create a GitHub
   token that can only read packages (a classic token with just
   `read:packages`, unless your account offers a narrower one for GHCR),
   then as the deploy user:

   ```sh
   sudo -u deploy -H docker login ghcr.io -u <github-user> --password-stdin
   ```

6. **SSH key for CI.** Generate it anywhere safe:

   ```sh
   ssh-keygen -t ed25519 -N '' -C mission-control-ci -f deploy_key
   ```

   Put the public key in `~deploy/.ssh/authorized_keys` with a forced
   command and every other feature disabled:

   ```
   restrict,command="/usr/local/bin/deploy" ssh-ed25519 AAAA...example mission-control-ci
   ```

   Whatever the client asks for arrives in `SSH_ORIGINAL_COMMAND`; the
   script accepts exactly `deploy <40 lowercase hex characters>`, `status`
   or `logs` and refuses everything else before running git or Docker.
   (Prefer this over `command="/usr/local/bin/deploy $SSH_ORIGINAL_COMMAND"`:
   there the user's shell would word-split and glob the untrusted string
   before the script sees it.) You may add `from="100.64.0.0/10"` (or the
   CI tag's addresses) to accept the key only from the private network.
   Store the private key as `DEPLOY_SSH_KEY` and delete local copies.

7. **Known hosts.** From a machine on the private network:

   ```sh
   ssh-keyscan -t ed25519 app-host.example.com 100.x.y.z
   ```

   Compare the fingerprints with `ssh-keygen -lf
   /etc/ssh/ssh_host_ed25519_key.pub` on the host, then store both lines
   as `DEPLOY_KNOWN_HOSTS`.

8. **First start.** Push to `main` (or run `/usr/local/bin/deploy deploy
   <sha of origin/main>` as the deploy user). Then create bot tokens:

   ```sh
   docker compose -f /srv/mission-control/compose.yaml --env-file /etc/mission-control/host.env \
     exec app mission-control create-token --name example-bot --scope read
   ```

   Other host-only commands (deleting a document, re-extracting one) are
   in [Admin commands](#admin-commands).

9. **Nightly dumps**: add the cron entry from [Database dumps](#database-dumps).

## Commands on the host over SSH

The CI key (or any key with the same forced command) can run:

| command | what it does |
|---|---|
| `ssh deploy@app-host.example.com deploy <sha>` | deploy that commit's image (it must be on `origin/main`) |
| `ssh deploy@app-host.example.com status` | the deployed commit and `docker compose ps` |
| `ssh deploy@app-host.example.com logs` | the last 200 lines of the app's logs |

Exit codes of `deploy`: 0 deployed, 1 failed (rolled back if possible),
2 invalid request, 3 commit not on `origin/main`, 4 another deploy is
running.

## Rollback

- **Automatic.** If the new app container is not healthy within
  `MC_HEALTH_TIMEOUT` seconds (default 180), `deploy` prints its logs,
  checks out the previously deployed commit, starts that image again and
  exits non-zero, which fails the workflow run.
- **Manual.** Revert the bad commit on `main` (CI deploys the revert), or
  as the deploy user on the host run `/usr/local/bin/deploy deploy <older
  sha on main>`; images of earlier commits stay in GHCR.
- **Migrations are forward-only.** The app applies migrations at startup,
  and an older binary refuses to start against a database with migrations
  it does not know (sqlx reports the newer version as missing). Rolling
  back across a deploy that added a migration therefore does not come up:
  `deploy` reports that the rollback is unhealthy too. Fix forward, or
  restore the last dump into a fresh database. Keep migrations additive
  (append-only, as `migrations/` already requires) so fixing forward is
  always possible.
