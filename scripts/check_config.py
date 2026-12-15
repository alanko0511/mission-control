"""Policy checks for the deployment files (compose, workflows, Dockerfile),
the Rust lint policy (workspace lint table, no suppression attributes) and
the wiring of the tests-touched check into scripts/check-config.sh.

Run through scripts/check-config.sh. Each check states a rule from
docs/deployment.md (the lint rule: CONTRIBUTING.md); a failure prints the
rule and exits non-zero.
Standard library (3.11+, for tomllib) plus PyYAML only.
"""

import os
import pathlib
import re
import sys
import tomllib

import yaml

ROOT = pathlib.Path(
    os.environ.get("CHECK_CONFIG_ROOT") or pathlib.Path(__file__).resolve().parent.parent
)
IMAGE = "${MC_IMAGE:-ghcr.io/alanko0511/mission-control}:${MC_IMAGE_TAG:-main}"
BIND = "${BIND_IP:-127.0.0.1}:"
PIPELINE = "pipeline.yml"
# The mc client binaries CI builds: target triple -> native runner.
MC_TARGETS = {
    "x86_64-unknown-linux-gnu": "ubuntu-24.04",
    "aarch64-apple-darwin": "macos-15",
}
MC_TAG = "mc-latest"
ON_MAIN = "github.event_name == 'push' && github.ref == 'refs/heads/main'"
DEPLOY_SECRETS = {
    "TS_OAUTH_CLIENT_ID",
    "TS_OAUTH_SECRET",
    "DEPLOY_HOST",
    "DEPLOY_USER",
    "DEPLOY_SSH_KEY",
    "DEPLOY_KNOWN_HOSTS",
}
# The private denylist of the repo hygiene check: a repository secret that
# only the config job and the e2e job's evidence scans read.
HYGIENE_SECRET = "HYGIENE_DENYLIST"
HYGIENE_ENV = {
    "HYGIENE_DENYLIST": "${{ secrets.HYGIENE_DENYLIST }}",
    "HYGIENE_PR_TITLE": "${{ github.event.pull_request.title }}",
    "HYGIENE_PR_BODY": "${{ github.event.pull_request.body }}",
    "HYGIENE_BASE_SHA": "${{ github.event.pull_request.base.sha || github.event.before }}",
    "HYGIENE_HEAD_SHA": "${{ github.event.pull_request.head.sha || github.event.after }}",
}

failures = []


def check(ok, rule):
    if not ok:
        failures.append(rule)


def load(path):
    file = ROOT / path
    if not file.is_file():
        failures.append(f"{path} exists")
        return None
    with file.open() as f:
        # PyYAML reads the key `on:` as boolean True; keep it as "on".
        data = yaml.load(f, Loader=_Loader)
    if not isinstance(data, dict):
        failures.append(f"{path} is a YAML mapping")
        return None
    return data


class _Loader(yaml.SafeLoader):
    pass


# YAML 1.1 booleans (on/off/yes/no) are plain strings in compose and Actions.
_Loader.yaml_implicit_resolvers = {
    k: [(tag, rx) for tag, rx in v if tag != "tag:yaml.org,2002:bool"]
    for k, v in yaml.SafeLoader.yaml_implicit_resolvers.items()
}
# Compose merge tags: keep the tagged value.
for _tag in ("!override", "!reset"):
    _Loader.add_constructor(
        _tag,
        lambda loader, node: (
            loader.construct_sequence(node)
            if isinstance(node, yaml.SequenceNode)
            else loader.construct_mapping(node)
            if isinstance(node, yaml.MappingNode)
            else loader.construct_scalar(node)
        ),
    )
_Loader.add_implicit_resolver(
    "tag:yaml.org,2002:bool", re.compile(r"^(?:true|false)$"), list("tf")
)


def text(path):
    file = ROOT / path
    if not file.is_file():
        failures.append(f"{path} exists")
        return ""
    return file.read_text()


def env_value(env, key):
    """A service's environment as a dict, whether written as list or map."""
    if isinstance(env, list):
        env = dict(item.split("=", 1) for item in env)
    return (env or {}).get(key)


def env_keys(env):
    if isinstance(env, list):
        return [item.split("=", 1)[0] for item in env]
    return list(env or {})


def check_compose():
    raw = text("compose.yaml")
    check("0.0.0.0" not in raw, "compose.yaml never binds 0.0.0.0")
    compose = load("compose.yaml")
    if compose is None:
        return
    services = compose.get("services", {})
    for name in ("app", "postgres", "meilisearch"):
        check(name in services, f"compose.yaml has a {name} service")
    for name, service in services.items():
        long_running = "profiles" not in service
        if long_running:
            check("healthcheck" in service, f"service {name} has a healthcheck")
        for port in service.get("ports", []):
            check(
                isinstance(port, str) and port.startswith(BIND),
                f"service {name} publishes ports only on {BIND}... (got {port!r})",
            )
    for name in ("postgres", "meilisearch"):
        check(
            not services.get(name, {}).get("ports"),
            f"{name} is not published to the host",
        )
    check(
        services.get("postgres", {}).get("image", "").startswith("postgres:17"),
        "postgres runs Postgres 17",
    )

    app = services.get("app", {})
    check(app.get("image") == IMAGE, f"app image is {IMAGE}")
    check("build" not in app, "compose.yaml never builds (the host pulls)")
    check(app.get("user") == "1000:1000", "app runs as 1000:1000")
    check(app.get("read_only") is True, "app has a read-only root filesystem")
    check(app.get("cap_drop") == ["ALL"], "app drops all capabilities")
    check(
        "no-new-privileges:true" in app.get("security_opt", []),
        "app sets no-new-privileges",
    )
    check(
        any(str(v).startswith("originals:") for v in app.get("volumes", [])),
        "app mounts the originals volume",
    )
    check(
        str(env_value(app.get("environment"), "ORIGINALS_DIR") or "").endswith(
            "/originals"
        ),
        "ORIGINALS_DIR is the originals/ subdirectory of the share",
    )
    # A variable the server no longer reads is a leftover from a removed
    # feature: drop it from compose (and .env.example) with the feature.
    server_source = "".join(
        p.read_text().split("#[cfg(test)]")[0] for p in sorted((ROOT / "src").rglob("*.rs"))
    )
    for key in env_keys(app.get("environment")):
        check(
            f'"{key}"' in server_source or f"`{key}`" in server_source,
            f"compose.yaml passes the app only variables the server reads (not {key})",
        )
    for service, secret in (
        ("app", "MEILI_MASTER_KEY"),
        ("postgres", "POSTGRES_PASSWORD"),
        ("meilisearch", "MEILI_MASTER_KEY"),
    ):
        value = str(env_value(services.get(service, {}).get("environment"), secret))
        check(":?" in value, f"{service} requires {secret} with ${{VAR:?...}}")

    originals = (compose.get("volumes") or {}).get("originals") or {}
    opts = originals.get("driver_opts") or {}
    check(opts.get("type") == "cifs", "originals is a CIFS named volume")
    check(
        opts.get("device") == "//${MC_SMB_HOST:?set MC_SMB_HOST}/${MC_SMB_SHARE:?set MC_SMB_SHARE}",
        "originals device is //MC_SMB_HOST/MC_SMB_SHARE (both required)",
    )
    for option in ("uid=1000", "gid=1000", "file_mode=0660", "dir_mode=0770", "vers=3.0"):
        check(option in opts.get("o", ""), f"originals mount options include {option}")
    check("${MC_SMB_PASS:?" in opts.get("o", ""), "MC_SMB_PASS is required")

    dump = services.get("dump")
    check(dump is not None, "compose.yaml has a dump service for nightly pg_dump")
    if dump:
        check("profiles" in dump, "dump only runs on demand (profile)")
        check("db-dumps" in str(dump), "dump writes to the share's db-dumps/")

    override = load("compose.override.yaml")
    if override:
        app = override.get("services", {}).get("app", {})
        check(app.get("build") == ".", "the dev override builds the image locally")
        check(
            any(str(v).startswith("./data") for v in app.get("volumes", [])),
            "the dev override bind-mounts ./data",
        )
        for name, service in override.get("services", {}).items():
            for port in service.get("ports", []):
                check(
                    str(port).startswith(("127.0.0.1:", BIND)),
                    f"dev override publishes {name} on loopback only",
                )


# compose.ci.yaml (the e2e job's stack): secrets are obvious examples.
CI_COMPOSE = "compose.ci.yaml"
CI_IMAGE = "mission-control:ci"
SECRET_NAME = re.compile(r"PASSWORD|SECRET|KEY|TOKEN")
EXAMPLE_PREFIX = "ci-example-"
INTERPOLATION = re.compile(r"\$\{([A-Za-z_][A-Za-z0-9_]*)([^}]*)\}")
# compose.yaml settings of the app the CI stack must keep.
APP_HARDENING = ("user", "read_only", "cap_drop", "security_opt", "tmpfs")


def is_example_secret(name, value):
    """An empty value (setting off), a ci-example-... literal, or
    ${NAME:-ci-example-...}."""
    value = "" if value is None else str(value)
    if value == "" or value.startswith(EXAMPLE_PREFIX):
        return True
    match = INTERPOLATION.fullmatch(value)
    return bool(
        match and match.group(1) == name and match.group(2).startswith(":-" + EXAMPLE_PREFIX)
    )


def check_ci_compose():
    """compose.ci.yaml: the e2e job's throwaway stack (docs/deployment.md,
    "The e2e job"). Loopback ports, example-only secrets, the locally built
    image, no SMB share, nothing restarts; images, app hardening and app
    environment as in compose.yaml."""
    raw = text(CI_COMPOSE)
    ci = load(CI_COMPOSE)
    if ci is None:
        return
    services = ci.get("services") or {}
    for name in ("app", "postgres", "meilisearch"):
        check(name in services, f"{CI_COMPOSE} has a {name} service")
    for name, service in services.items():
        check(
            service.get("restart") == "no",
            f'{CI_COMPOSE}: every service has restart: "no" (not {name})',
        )
        for port in service.get("ports") or []:
            check(
                isinstance(port, str) and port.startswith("127.0.0.1:"),
                f"{CI_COMPOSE}: service {name} publishes ports only on 127.0.0.1 (got {port!r})",
            )
        environment = service.get("environment") or {}
        for key in env_keys(environment):
            if SECRET_NAME.search(key):
                check(
                    is_example_secret(key, env_value(environment, key)),
                    f"{CI_COMPOSE}: service {name} sets {key} to an example value "
                    f"(empty, {EXAMPLE_PREFIX}... or ${{{key}:-{EXAMPLE_PREFIX}...}})",
                )
    # A secret interpolated anywhere (e.g. inside DATABASE_URL) has an
    # example default, so the stack never asks for a real one.
    for match in INTERPOLATION.finditer(raw):
        if SECRET_NAME.search(match.group(1)):
            check(
                match.group(2).startswith(":-" + EXAMPLE_PREFIX),
                f"{CI_COMPOSE}: ${{{match.group(1)}...}} has a {EXAMPLE_PREFIX} default",
            )
    parsed = yaml.safe_dump(ci, width=1000)
    check(
        "cifs" not in parsed.lower() and "MC_SMB_" not in parsed,
        f"{CI_COMPOSE}: no CIFS / MC_SMB_* (originals is a local volume)",
    )
    app = services.get("app") or {}
    check(
        app.get("image") == CI_IMAGE and app.get("pull_policy") == "never" and "build" not in app,
        f"{CI_COMPOSE}: app runs the locally built {CI_IMAGE} (pull_policy: never)",
    )
    check(
        any(str(v).startswith("originals:") for v in app.get("volumes", [])),
        f"{CI_COMPOSE}: app mounts the originals volume",
    )

    production = load("compose.yaml")
    if production is None:
        return
    prod_services = production.get("services") or {}
    for name in ("postgres", "meilisearch"):
        check(
            (services.get(name) or {}).get("image") == (prod_services.get(name) or {}).get("image"),
            f"{CI_COMPOSE}: {name} uses the image of compose.yaml",
        )
    prod_app = prod_services.get("app") or {}
    for key in APP_HARDENING:
        check(app.get(key) == prod_app.get(key), f"{CI_COMPOSE}: app keeps compose.yaml's {key}")
    check(
        (app.get("healthcheck") or {}).get("test") == (prod_app.get("healthcheck") or {}).get("test"),
        f"{CI_COMPOSE}: app keeps compose.yaml's healthcheck",
    )
    check(
        sorted(env_keys(app.get("environment"))) == sorted(env_keys(prod_app.get("environment"))),
        f"{CI_COMPOSE}: app gets the environment variables of compose.yaml",
    )


def uses_are_pinned(path, workflow):
    for job in (workflow.get("jobs") or {}).values():
        for step in job.get("steps", []):
            uses = step.get("uses")
            if uses and not uses.startswith("./"):
                ref = uses.rpartition("@")[2]
                check(
                    re.fullmatch(r"v\d+|[0-9a-f]{40}", ref) is not None,
                    f"{path}: {uses} is pinned to a major tag or a commit SHA",
                )


def no_secrets_in_scripts(path, workflow):
    for name, job in (workflow.get("jobs") or {}).items():
        for step in job.get("steps", []):
            check(
                "secrets." not in step.get("run", ""),
                f"{path}: job {name} passes secrets through env:, never in run:",
            )


# Event data an outside contributor controls (titles, bodies, branch names,
# commit messages): expanded inside run: it becomes shell code.
UNTRUSTED_EXPRESSION = re.compile(r"\$\{\{[^}]*\bgithub\.(?:event\.|head_ref\b)")


def no_event_data_in_scripts(path, workflow):
    for name, job in (workflow.get("jobs") or {}).items():
        for step in job.get("steps", []):
            check(
                not UNTRUSTED_EXPRESSION.search(str(step.get("run", ""))),
                f"{path}: job {name} passes untrusted github.event / github.head_ref "
                "values through env:, never in run:",
            )


def tool_is_pinned(job, tool):
    """The config job downloads <tool> at a pinned version and checks its
    SHA-256 (both in the job's env:), instead of taking the runner's or
    apt's version."""
    prefix = tool.upper()
    env = job.get("env") or {}
    version = str(env.get(f"{prefix}_VERSION", ""))
    digest = str(env.get(f"{prefix}_SHA256", ""))
    check(
        re.fullmatch(r"\d+\.\d+\.\d+", version) is not None,
        f"{PIPELINE}: config job pins {prefix}_VERSION (x.y.z)",
    )
    check(
        re.fullmatch(r"[0-9a-f]{64}", digest) is not None,
        f"{PIPELINE}: config job pins {prefix}_SHA256 (64 hex characters)",
    )
    runs = [str(s.get("run", "")) for s in job.get("steps") or []]
    check(
        any(
            f"${{{prefix}_VERSION}}" in r
            and f"${{{prefix}_SHA256}}" in r
            and "sha256sum -c" in r
            for r in runs
        ),
        f"{PIPELINE}: config job downloads {tool} ${{{prefix}_VERSION}} and verifies ${{{prefix}_SHA256}}",
    )
    check(
        not any(re.search(rf"apt(-get)? install[^\n]*\b{tool}\b", r) for r in runs),
        f"{PIPELINE}: config job does not install {tool} from apt",
    )


def as_list(value):
    if value is None:
        return []
    return value if isinstance(value, list) else [value]


def check_pipeline():
    workflows = ROOT / ".github" / "workflows"
    files = sorted(p.name for p in workflows.iterdir()) if workflows.is_dir() else []
    check(
        files == ["pipeline.yml"],
        f".github/workflows holds one workflow, pipeline.yml (got {files})",
    )
    pipeline = load(f".github/workflows/{PIPELINE}")
    if pipeline is None:
        return
    raw = text(f".github/workflows/{PIPELINE}")
    check(pipeline.get("name") == "Pipeline", f"{PIPELINE} is named Pipeline")

    # Triggers: pull requests run once (pull_request); main runs on push.
    # No workflow_call, workflow_dispatch or pull_request_target.
    triggers = pipeline.get("on") or {}
    check(
        isinstance(triggers, dict) and set(triggers) == {"pull_request", "push"},
        f"{PIPELINE} triggers only on pull_request and push (got {sorted(triggers)})",
    )
    check(
        set((triggers.get("push") or {})) == {"branches"}
        and (triggers.get("push") or {}).get("branches") == ["main"],
        f"{PIPELINE} pushes: branches [main] only (pull requests run once, via pull_request)",
    )
    check(
        pipeline.get("permissions") == {"contents": "read"},
        f"{PIPELINE}: default permissions contents: read",
    )
    concurrency = pipeline.get("concurrency") or {}
    check(
        concurrency.get("group") == "pipeline-${{ github.workflow }}-${{ github.ref }}",
        f"{PIPELINE}: concurrency group per workflow and ref",
    )
    check(
        concurrency.get("cancel-in-progress") == "${{ github.event_name == 'pull_request' }}",
        f"{PIPELINE}: only pull request runs are cancelled; runs on main (deploys) never are",
    )

    jobs = pipeline.get("jobs") or {}
    check(
        set(jobs) == {"rust", "config", "build", "deploy", "mc", "mc-release", "e2e"},
        f"{PIPELINE} jobs are rust, config, build, deploy, mc, mc-release, e2e (got {sorted(jobs)})",
    )
    for name in ("rust", "config", "build"):
        check(
            "name" not in (jobs.get(name) or {}),
            f"job {name} has no display name (its status check is reported as {name!r})",
        )
    rust = jobs.get("rust") or {}
    config = jobs.get("config") or {}
    build = jobs.get("build") or {}
    job = jobs.get("deploy") or {}

    # Stages: CI (rust, config) -> build -> deploy, each only after the
    # previous ones passed.
    for name in ("rust", "config"):
        check(not (jobs.get(name) or {}).get("needs"), f"job {name} starts first (no needs)")
    check(
        sorted(as_list(build.get("needs"))) == ["config", "rust"],
        "build needs [rust, config]",
    )
    check(as_list(job.get("needs")) == ["build"], "deploy needs build")
    for name in ("rust", "config", "build"):
        check(
            "if" not in (jobs.get(name) or {}),
            f"job {name} runs for pull requests and pushes alike (no if:)",
        )
    check(job.get("if") == ON_MAIN, "deploy runs only on push to main (never for pull requests)")
    # The mc client jobs sit beside the image pipeline: nothing in it waits
    # for them, so they never hold up or block a deploy.
    for name in ("rust", "config", "build", "deploy"):
        needs = set(as_list((jobs.get(name) or {}).get("needs")))
        check(
            not needs & {"mc", "mc-release"},
            f"job {name} does not need the mc jobs",
        )
    # Only the release job may write to the repository (it publishes the
    # mc-latest release); every other job reads.
    for name, other in jobs.items():
        if name != "mc-release":
            check(
                (other.get("permissions") or {}).get("contents", "read") == "read",
                f"job {name} has contents: read (only mc-release writes)",
            )
    for name, other in jobs.items():
        for step in other.get("steps") or []:
            if str(step.get("uses", "")).startswith("actions/checkout@"):
                check(
                    (step.get("with") or {}).get("persist-credentials") is False,
                    f"job {name}: checkout uses persist-credentials: false",
                )

    # CI stage.
    # The repo is a Cargo workspace (server + crates/mc): check all of it.
    rust_raw = yaml.safe_dump(rust, width=1000)
    for needle, rule in (
        ("cargo fmt --all --check", "rust job checks formatting of the whole workspace"),
        (
            "cargo clippy --workspace --all-targets -- -D warnings",
            "rust job runs clippy -D warnings on the whole workspace",
        ),
        ("cargo build --workspace --locked", "rust job builds the whole workspace"),
        ("cargo test --workspace --locked", "rust job runs the whole workspace's tests"),
        ("postgres:17", "rust job tests against Postgres 17"),
        ("Swatinem/rust-cache", "rust job caches cargo"),
    ):
        check(needle in rust_raw, rule)
    check(
        "check-config.sh" in yaml.safe_dump(config, width=1000),
        "config job runs the config checks",
    )
    for tool in ("actionlint", "shellcheck"):
        tool_is_pinned(config, tool)
    check_hygiene_inputs(config)
    check_hygiene_denylist_everywhere(jobs)

    # Build stage.
    check(build.get("runs-on") == "ubuntu-24.04-arm", "the image builds on native arm64")
    # Expressions are not allowed in permissions:, so packages: write cannot
    # depend on the event; build is the one job that has it.
    check(
        build.get("permissions") == {"contents": "read", "packages": "write"},
        "build alone gets packages: write",
    )
    for name, other in jobs.items():
        if name != "build":
            check(
                "packages" not in (other.get("permissions") or {}),
                f"job {name} has no packages permission",
            )
    build_raw = yaml.safe_dump(build, width=1000)
    for needle, rule in (
        ("docker/login-action", "build logs in to GHCR"),
        ("docker/build-push-action", "build uses build-push-action"),
        ("type=gha,scope=linux-arm64", "build caches layers in GitHub Actions (scope linux-arm64)"),
        ("ghcr.io/${{ github.repository }}:${{ github.sha }}", "image tagged with the sha"),
        ("ghcr.io/${{ github.repository }}:main", "image tagged main"),
        ("org.opencontainers.image.revision=${{ github.sha }}", "image labelled with its revision"),
        ("secrets.GITHUB_TOKEN", "GHCR login uses GITHUB_TOKEN"),
    ):
        check(needle in build_raw, rule)
    # Pull requests get a dry run: the image builds, nothing logs in to GHCR
    # or pushes, and the layer cache is only read.
    on_push = "github.event_name == 'push'"
    build_steps = build.get("steps") or []
    login = [s for s in build_steps if str(s.get("uses", "")).startswith("docker/login-action@")]
    check(
        len(login) == 1 and login[0].get("if") == on_push,
        f"build logs in to GHCR only on push (if: {on_push})",
    )
    for step in build_steps:
        if "secrets." in yaml.safe_dump(step, width=1000):
            check(step.get("if") == on_push, "build uses secrets only in steps gated on push")
    image = [s for s in build_steps if str(s.get("uses", "")).startswith("docker/build-push-action@")]
    inputs = (image[0].get("with") or {}) if len(image) == 1 else {}
    check(
        inputs.get("push") == "${{ %s }}" % on_push,
        "build pushes the image only on push (pull requests are a dry run)",
    )
    check(
        inputs.get("cache-from") == "type=gha,scope=linux-arm64",
        "build reads the GitHub Actions layer cache (scope linux-arm64)",
    )
    check(
        inputs.get("cache-to")
        == "${{ %s && 'type=gha,scope=linux-arm64,mode=max' || '' }}" % on_push,
        "build writes the layer cache only on push (pull requests only read it)",
    )

    # Deploy stage.
    check(job.get("environment") == "production", "deploy runs in the production environment")
    check(job.get("permissions") == {"contents": "read"}, "deploy job: contents: read")
    steps = job.get("steps", [])
    tailscale = [s for s in steps if str(s.get("uses", "")).startswith("tailscale/github-action@")]
    check(len(tailscale) == 1, "deploy joins the tailnet with tailscale/github-action")
    if tailscale:
        inputs = tailscale[0].get("with", {})
        check(
            inputs.get("oauth-client-id") == "${{ secrets.TS_OAUTH_CLIENT_ID }}"
            and inputs.get("oauth-secret") == "${{ secrets.TS_OAUTH_SECRET }}"
            and inputs.get("tags") == "tag:ci",
            "tailscale uses the OAuth client secrets and tag:ci",
        )
    scripts = "\n".join(s.get("run", "") for s in steps)
    check("docker" not in scripts, "the deploy job never runs docker itself (the host does)")
    check(
        'ssh "${ssh_opts[@]}" "$DEPLOY_USER@$DEPLOY_HOST" "deploy $GITHUB_SHA"' in scripts,
        'deploy runs exactly: ssh <opts> "$DEPLOY_USER@$DEPLOY_HOST" "deploy $GITHUB_SHA"',
    )
    for option in ("StrictHostKeyChecking=yes", "UserKnownHostsFile=", "IdentitiesOnly=yes"):
        check(option in scripts, f"ssh uses {option}")
    check("umask 077" in scripts or "chmod 600" in scripts, "key files are 0600")
    check(
        any("rm -f" in s.get("run", "") and s.get("if") == "always()" for s in steps),
        "deploy always removes the SSH key",
    )
    used = set(re.findall(r"secrets\.([A-Z_]+)", raw))
    check(
        used - {"GITHUB_TOKEN"} == DEPLOY_SECRETS | {HYGIENE_SECRET},
        f"{PIPELINE} uses exactly the documented secrets (got {sorted(used)})",
    )
    for name, other in jobs.items():
        allowed = {"GITHUB_TOKEN"} | ({HYGIENE_SECRET} if name in ("config", "e2e") else set())
        if name != "deploy":
            check(
                set(re.findall(r"secrets\.([A-Z_]+)", yaml.safe_dump(other, width=1000)))
                <= allowed,
                f"job {name} uses no deploy secrets (only the deploy job does; "
                f"config and e2e read only {HYGIENE_SECRET})",
            )
    for secret in ("DEPLOY_USER", "DEPLOY_HOST", "DEPLOY_SSH_KEY", "DEPLOY_KNOWN_HOSTS"):
        check(
            any(
                (s.get("env") or {}).get(secret) == "${{ secrets.%s }}" % secret
                for s in steps
            ),
            f"{secret} reaches the script through env:",
        )
    check_mc_jobs(jobs)
    check_e2e_job(jobs)
    uses_are_pinned(PIPELINE, pipeline)
    no_secrets_in_scripts(PIPELINE, pipeline)
    no_event_data_in_scripts(PIPELINE, pipeline)


def check_hygiene_inputs(config):
    """The config job runs the repo hygiene check (scripts/check-config.sh)
    over the full history, with the pull request and the commit range
    passed only through env: (docs/deployment.md, "Repo hygiene inputs")."""
    steps = config.get("steps") or []
    checkouts = [s for s in steps if str(s.get("uses", "")).startswith("actions/checkout@")]
    check(
        len(checkouts) == 1 and (checkouts[0].get("with") or {}).get("fetch-depth") == 0,
        f"{PIPELINE}: config job checks out the full history (fetch-depth: 0)",
    )
    runs = [s for s in steps if "check-config.sh" in str(s.get("run", ""))]
    env = (runs[0].get("env") or {}) if len(runs) == 1 else {}
    for key, value in HYGIENE_ENV.items():
        check(
            env.get(key) == value,
            f"{PIPELINE}: the check-config step gets {key}: {value} through env:",
        )


HYGIENE_RUNS = ("check_hygiene.py", "check-config.sh")
# The tests-touched check (CONTRIBUTING.md) runs in the config job through
# scripts/check-config.sh, over the range the hygiene inputs pass; each
# command on a line of its own, nothing that would ignore its status.
TESTS_TOUCHED_COMMANDS = ("scripts/test-tests-touched.sh", "python3 scripts/check_tests_touched.py")


def check_tests_touched_wiring():
    lines = {line.strip() for line in text("scripts/check-config.sh").splitlines()}
    check(
        all(command in lines for command in TESTS_TOUCHED_COMMANDS),
        "scripts/check-config.sh runs " + " and ".join(TESTS_TOUCHED_COMMANDS),
    )


def check_hygiene_denylist_everywhere(jobs):
    """In CI the hygiene check fails without its private denylist, so every
    step that runs it gets the secret (docs/deployment.md)."""
    value = "${{ secrets.%s }}" % HYGIENE_SECRET
    for job in jobs.values():
        for step in job.get("steps") or []:
            if any(run in str(step.get("run", "")) for run in HYGIENE_RUNS):
                check(
                    (step.get("env") or {}).get(HYGIENE_SECRET) == value,
                    f"{PIPELINE}: every step that runs the hygiene check gets "
                    f"{HYGIENE_SECRET}: {value}",
                )


E2E_ACTIONS = ("actions/", "docker/", "Swatinem/rust-cache@")
EXTRA_SCAN = "check_hygiene.py --extra-path"
SAME_REPO_PR = (
    "github.event_name == 'pull_request' && "
    "github.event.pull_request.head.repo.full_name == github.repository"
)


def check_e2e_job(jobs):
    """e2e: the app in compose.ci.yaml, real mc commands, evidence that
    passes the hygiene check before anything is published
    (docs/deployment.md, "The e2e job"). Never gates build or deploy."""
    e2e = jobs.get("e2e") or {}
    check(sorted(as_list(e2e.get("needs"))) == ["config", "rust"], "e2e needs [rust, config]")
    for name, other in jobs.items():
        check(
            "e2e" not in as_list(other.get("needs")),
            f"no job needs e2e (it never holds up build or deploy): {name} does",
        )
    check(e2e.get("runs-on") == "ubuntu-24.04-arm", "e2e runs on native arm64 (like build)")
    timeout = e2e.get("timeout-minutes")
    check(
        isinstance(timeout, int) and 0 < timeout <= 30,
        "e2e has timeout-minutes of at most 30",
    )
    check(
        e2e.get("permissions") == {"contents": "read", "pull-requests": "write"},
        "e2e has exactly contents: read and pull-requests: write",
    )
    for name, other in jobs.items():
        if name != "e2e":
            check(
                "pull-requests" not in (other.get("permissions") or {}),
                f"job {name} has no pull-requests permission (only e2e comments)",
            )
    steps = e2e.get("steps") or []
    for step in steps:
        uses = str(step.get("uses", ""))
        check(
            not uses or uses.startswith(E2E_ACTIONS),
            f"e2e uses only actions/*, docker/* and Swatinem/rust-cache actions (not {uses})",
        )

    images = [s for s in steps if str(s.get("uses", "")).startswith("docker/build-push-action@")]
    inputs = (images[0].get("with") or {}) if len(images) == 1 else {}
    check(
        inputs.get("load") is True
        and inputs.get("push") in (None, False)
        and inputs.get("tags") == CI_IMAGE
        and inputs.get("platforms") == "linux/arm64",
        f"e2e builds {CI_IMAGE} locally (load: true, no push) for linux/arm64",
    )
    check(
        inputs.get("cache-from") == "type=gha,scope=linux-arm64" and "cache-to" not in inputs,
        f"e2e builds {CI_IMAGE} locally (load: true, no push) and only reads the layer "
        "cache (no cache-to)",
    )
    check(
        e2e.get("env", {}).get("COMPOSE_FILE") == CI_COMPOSE,
        f"e2e runs docker compose on {CI_COMPOSE} only (COMPOSE_FILE)",
    )
    runs = [str(s.get("run", "")) for s in steps]
    check(
        any("up -d --wait" in r for r in runs),
        "e2e starts the stack with docker compose up -d --wait",
    )
    check(
        any("down -v" in str(s.get("run", "")) and s.get("if") == "always()" for s in steps),
        "e2e always tears the stack down (docker compose ... down -v, if: always())",
    )
    seeding = [r for r in runs if "create-token" in r]
    check(
        # Two tokens (read/write and read-only), each masked.
        len(seeding) == 1 and seeding[0].count("::add-mask::") >= 2,
        "e2e masks each token (::add-mask::) right after creating it",
    )
    check(any("scripts/e2e.sh" in r for r in runs), "e2e runs scripts/e2e.sh")
    check(
        any("--test meili -- --ignored" in r for r in runs),
        "e2e runs the ignored Meilisearch tests",
    )

    # The evidence: scanned, then uploaded, summarised and commented on.
    for step in steps:
        if (step.get("env") or {}).get(HYGIENE_SECRET) is not None:
            check(
                EXTRA_SCAN in str(step.get("run", ""))
                and step["env"][HYGIENE_SECRET] == "${{ secrets.%s }}" % HYGIENE_SECRET,
                f"e2e reads {HYGIENE_SECRET} only in steps that run {EXTRA_SCAN}",
            )
    scans = [s for s in steps if s.get("id") == "evidence-scan"]
    check(
        len(scans) == 1 and EXTRA_SCAN in str(scans[0].get("run", "")),
        f"e2e has an evidence-scan step running {EXTRA_SCAN}",
    )
    scanned = "steps.evidence-scan.outcome == 'success'"
    position = steps.index(scans[0]) if len(scans) == 1 else len(steps)
    uploads = [s for s in steps if str(s.get("uses", "")).startswith("actions/upload-artifact@")]
    check(
        len(uploads) == 1
        and steps.index(uploads[0]) > position
        and scanned in str(uploads[0].get("if", ""))
        and (uploads[0].get("with") or {}).get("retention-days") == 14,
        "e2e uploads the evidence only after the evidence hygiene scan passed "
        "(retention-days: 14)",
    )
    summaries = [s for s in steps if "GITHUB_STEP_SUMMARY" in str(s.get("run", ""))]
    check(
        bool(summaries)
        and all(steps.index(s) > position and scanned in str(s.get("if", "")) for s in summaries),
        "e2e writes the step summary only after the evidence hygiene scan passed",
    )
    comments = [s for s in steps if "<!-- mc-e2e-evidence -->" in str(s.get("run", ""))]
    comment = comments[0] if len(comments) == 1 else {}
    condition = str(comment.get("if", ""))
    check(
        bool(comment)
        and steps.index(comment) > position
        and scanned in condition
        and "steps.artifact.outcome == 'success'" in condition
        and SAME_REPO_PR in condition,
        "e2e comments only on same-repo pull requests, after the evidence scan and upload",
    )
    script = str(comment.get("run", ""))
    check(
        EXTRA_SCAN in script
        and "gh api" in script
        and script.index(EXTRA_SCAN) < script.index("gh api")
        and (comment.get("env") or {}).get("GH_TOKEN") == "${{ github.token }}",
        f"e2e scans the comment text ({EXTRA_SCAN}) before posting it with gh and github.token",
    )


def check_mc_jobs(jobs):
    """mc: release binaries per target, as workflow artifacts on every run.
    mc-release: on push to main, publish them to the rolling mc-latest
    prerelease."""
    mc = jobs.get("mc") or {}
    check(not mc.get("needs"), "job mc starts first (no needs; builds beside CI)")
    check("if" not in mc, "job mc runs for pull requests and pushes alike (no if:)")
    check(mc.get("permissions") == {"contents": "read"}, "job mc: contents: read")
    include = ((mc.get("strategy") or {}).get("matrix") or {}).get("include") or []
    got = {str(i.get("target")): str(i.get("os")) for i in include}
    check(got == MC_TARGETS, f"job mc builds {MC_TARGETS} natively (got {got})")
    check(mc.get("runs-on") == "${{ matrix.os }}", "job mc runs on the matrix runner")
    check(
        (mc.get("strategy") or {}).get("fail-fast") is False,
        "job mc: one target failing does not cancel the other (fail-fast: false)",
    )
    mc_steps = mc.get("steps") or []
    mc_raw = yaml.safe_dump(mc, width=1000)
    for needle, rule in (
        (
            "cargo build --release --locked -p mc --target ${{ matrix.target }}",
            "job mc builds the mc release binary for the matrix target",
        ),
        ("Swatinem/rust-cache", "job mc caches cargo"),
        ("mc-${{ matrix.target }}.tar.gz", "job mc packages mc-<target>.tar.gz"),
        ("shasum -a 256", "job mc writes a .sha256 next to the tarball"),
    ):
        check(needle in mc_raw, rule)
    uploads = [s for s in mc_steps if str(s.get("uses", "")).startswith("actions/upload-artifact@")]
    check(len(uploads) == 1, "job mc uploads one workflow artifact per target")
    inputs = (uploads[0].get("with") or {}) if uploads else {}
    check(
        inputs.get("name") == "mc-${{ matrix.target }}",
        "job mc names its artifact mc-<target>",
    )
    check(inputs.get("if-no-files-found") == "error", "job mc fails when there is nothing to upload")
    check(
        isinstance(inputs.get("retention-days"), int) and 1 <= inputs["retention-days"] <= 90,
        "job mc sets the artifact retention-days",
    )
    check(
        all("if" not in s for s in uploads),
        "job mc uploads artifacts on every run, pull requests included",
    )

    release = jobs.get("mc-release") or {}
    check(as_list(release.get("needs")) == ["mc"], "mc-release needs mc")
    check(release.get("if") == ON_MAIN, "mc-release runs only on push to main")
    check(
        release.get("permissions") == {"contents": "write"},
        "mc-release alone gets contents: write (and nothing else)",
    )
    concurrency = release.get("concurrency") or {}
    check(
        concurrency.get("group") == "mc-release"
        and concurrency.get("cancel-in-progress") is False,
        "mc-release runs one at a time and is never cancelled mid-publish",
    )
    release_steps = release.get("steps") or []
    check(
        not any(str(s.get("uses", "")).startswith("actions/checkout@") for s in release_steps),
        "mc-release does not check out the repository (it only publishes artifacts)",
    )
    check(
        any(
            str(s.get("uses", "")).startswith("actions/download-artifact@")
            and (s.get("with") or {}).get("pattern") == "mc-*"
            for s in release_steps
        ),
        "mc-release downloads the mc-* artifacts of this run",
    )
    publish = [s for s in release_steps if "gh release" in str(s.get("run", ""))]
    check(len(publish) == 1, "mc-release publishes with the gh CLI in one step")
    step = publish[0] if publish else {}
    script = str(step.get("run", ""))
    check(
        (step.get("env") or {}).get("GH_TOKEN") == "${{ github.token }}",
        "mc-release authenticates gh with github.token only",
    )
    for needle, rule in (
        (f"TAG: {MC_TAG}", f"mc-release publishes the {MC_TAG} release"),
        ("sha256sum -c", "mc-release verifies the checksums before publishing"),
        ("--prerelease", f"{MC_TAG} is a prerelease"),
        ("--clobber", f"mc-release replaces the {MC_TAG} assets"),
        ("$GITHUB_SHA", f"mc-release points {MC_TAG} at the pushed commit"),
    ):
        check(needle in script or needle in yaml.safe_dump(step, width=1000), rule)


def check_docker():
    dockerfile = text("Dockerfile")
    for needle, rule in (
        ("ARG TARGETARCH", "the Dockerfile picks ONNX Runtime by TARGETARCH"),
        ("sha256sum -c", "downloads are checksum-verified"),
        ("cargo chef", "dependencies are cached with cargo-chef"),
        ("USER 1000:1000", "the image runs as 1000:1000"),
        ('HEALTHCHECK', "the image has a HEALTHCHECK"),
        ('"mission-control", "healthcheck"', "the HEALTHCHECK uses the built-in probe"),
    ):
        check(needle in dockerfile, rule)
    # The repo is a Cargo workspace; the image holds only the server.
    check(
        "cargo build --release --locked --bin mission-control" in dockerfile,
        "the image builds only the server binary (--bin mission-control)",
    )
    shipped = re.findall(r"^COPY --from=builder (\S+)", dockerfile, re.M)
    check(
        shipped == ["/src/target/release/mission-control"],
        f"the image ships only the mission-control binary from the builder (got {shipped})",
    )
    ignored = text(".dockerignore").split()
    for entry in ("target", ".git", ".env", "data"):
        check(any(line.strip("/") == entry for line in ignored), f".dockerignore excludes {entry}")
    check(
        not any(line.strip("/") in ("crates", "crates/mc", "crates/mc-rules") for line in ignored),
        ".dockerignore keeps crates/ (cargo resolves every workspace member)",
    )


def check_env_example():
    env = text(".env.example")
    for key in (
        "MC_SMB_HOST=nas.example.com",
        "MC_SMB_SHARE=documents",
        "MC_SMB_USER=",
        "MC_SMB_PASS=change-me",
        "POSTGRES_PASSWORD=change-me",
        "BIND_IP=",
        "MC_IMAGE_TAG=",
    ):
        check(key in env, f".env.example documents {key.split('=')[0]}")


# The lint levels every package inherits ([lints] workspace = true).
WORKSPACE_LINTS = {
    "clippy": {
        "unwrap_used": "deny",
        "expect_used": "deny",
        "panic": "deny",
        "todo": "deny",
        "unimplemented": "deny",
        "dbg_macro": "deny",
        "allow_attributes": "deny",
        "allow_attributes_without_reason": "deny",
    },
    "rust": {"unsafe_code": "forbid"},
}
# `#[allow(`, `#![expect(`, `#[cfg_attr(test, allow(`: a lint suppressed in
# place instead of fixed.
SUPPRESSION = re.compile(r"#!?\[\s*(?:cfg_attr\s*\(.*\b)?(?:allow|expect)\s*\(")
NOT_SOURCE = {".git", "target"}


def check_light_client():
    """mc is a light client: at run time it may share only the std-only
    rules crate with the server, never the server crate itself."""
    try:
        mc = tomllib.loads(text("crates/mc/Cargo.toml"))
        rules = tomllib.loads(text("crates/mc-rules/Cargo.toml"))
    except tomllib.TOMLDecodeError as e:
        failures.append(f"crates/mc and crates/mc-rules have valid Cargo.toml files ({e})")
        return
    local = sorted(
        name
        for name, spec in mc.get("dependencies", {}).items()
        if isinstance(spec, dict) and "path" in spec and name != "mc-rules"
    )
    check(
        not local and "mission-control" not in mc.get("dependencies", {}),
        "crates/mc [dependencies] name no workspace crate but mc-rules (mc stays light)"
        + (f": {', '.join(local)}" if local else ""),
    )
    target_dependencies = [
        spec.get(table)
        for spec in rules.get("target", {}).values()
        for table in ("dependencies", "build-dependencies")
    ]
    check(
        not rules.get("dependencies")
        and not rules.get("build-dependencies")
        and not any(target_dependencies),
        "crates/mc-rules has no runtime dependencies: nothing in [dependencies], "
        "[build-dependencies] or [target.*.dependencies] (std only; mc and the server "
        "share it; [dev-dependencies] are fine)",
    )


def check_rust_lints():
    try:
        manifest = tomllib.loads(text("Cargo.toml"))
    except tomllib.TOMLDecodeError as e:
        failures.append(f"Cargo.toml is valid TOML ({e})")
        return
    workspace = manifest.get("workspace", {})
    lints = workspace.get("lints", {})
    for tool, levels in WORKSPACE_LINTS.items():
        for lint, level in levels.items():
            check(
                lints.get(tool, {}).get(lint) == level,
                f'Cargo.toml [workspace.lints.{tool}] sets {lint} = "{level}"',
            )
    for member in workspace.get("members", []):
        path = pathlib.PurePosixPath(member) / "Cargo.toml"
        try:
            package = tomllib.loads(text(str(path)))
        except tomllib.TOMLDecodeError:
            package = {}
        prefix = "" if member == "." else f"{member.rstrip('/')}/"
        check(
            package.get("lints") == {"workspace": True},
            f"workspace member {prefix} has [lints] workspace = true",
        )

    found = []
    for directory, subdirectories, files in os.walk(ROOT, followlinks=True):
        subdirectories[:] = sorted(d for d in subdirectories if d not in NOT_SOURCE)
        for name in sorted(files):
            if not name.endswith(".rs"):
                continue
            file = pathlib.Path(directory) / name
            for number, line in enumerate(file.read_text().splitlines(), 1):
                if SUPPRESSION.search(line):
                    found.append(f"{file.relative_to(ROOT)}:{number}")
    check(
        not found,
        "no lint suppression attributes in Rust sources: "
        f"{', '.join(found)} (fix the code; clippy.toml covers tests)",
    )


def main():
    check_compose()
    check_ci_compose()
    check_pipeline()
    check_docker()
    check_env_example()
    check_rust_lints()
    check_light_client()
    check_tests_touched_wiring()
    for rule in failures:
        print(f"FAIL: {rule}")
    if failures:
        print(f"{len(failures)} config check(s) failed")
        return 1
    print("config policy checks passed")
    return 0


if __name__ == "__main__":
    sys.exit(main())
