"""Policy checks for the deployment files (compose, workflows, Dockerfile).

Run through scripts/check-config.sh. Each check states a rule from
docs/deployment.md; a failure prints the rule and exits non-zero.
Standard library plus PyYAML only.
"""

import pathlib
import re
import sys

import yaml

ROOT = pathlib.Path(__file__).resolve().parent.parent
IMAGE = "${MC_IMAGE:-ghcr.io/alanko0511/mission-control}:${MC_IMAGE_TAG:-main}"
BIND = "${BIND_IP:-127.0.0.1}:"
DEPLOY_SECRETS = {
    "TS_OAUTH_CLIENT_ID",
    "TS_OAUTH_SECRET",
    "DEPLOY_HOST",
    "DEPLOY_USER",
    "DEPLOY_SSH_KEY",
    "DEPLOY_KNOWN_HOSTS",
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
        f"ci.yml config job pins {prefix}_VERSION (x.y.z)",
    )
    check(
        re.fullmatch(r"[0-9a-f]{64}", digest) is not None,
        f"ci.yml config job pins {prefix}_SHA256 (64 hex characters)",
    )
    runs = [str(s.get("run", "")) for s in job.get("steps") or []]
    check(
        any(
            f"${{{prefix}_VERSION}}" in r
            and f"${{{prefix}_SHA256}}" in r
            and "sha256sum -c" in r
            for r in runs
        ),
        f"ci.yml config job downloads {tool} ${{{prefix}_VERSION}} and verifies ${{{prefix}_SHA256}}",
    )
    check(
        not any(re.search(rf"apt(-get)? install[^\n]*\b{tool}\b", r) for r in runs),
        f"ci.yml config job does not install {tool} from apt",
    )


def check_ci():
    ci = load(".github/workflows/ci.yml")
    if ci is None:
        return
    triggers = ci.get("on") or {}
    check(
        "pull_request" in triggers and "push" in triggers,
        "ci.yml runs on pull_request and push",
    )
    check(
        (triggers.get("push") or {}).get("branches") == ["main"],
        "ci.yml pushes: branches [main] only (pull requests run once, via pull_request)",
    )
    check("pull_request_target" not in triggers, "ci.yml never uses pull_request_target")
    check(ci.get("permissions") == {"contents": "read"}, "ci.yml: permissions contents: read")
    raw = text(".github/workflows/ci.yml")
    for needle, rule in (
        ("cargo fmt --check", "ci.yml checks formatting"),
        ("cargo clippy --all-targets -- -D warnings", "ci.yml runs clippy -D warnings"),
        ("cargo build", "ci.yml builds"),
        ("cargo test", "ci.yml runs the tests"),
        ("postgres:17", "ci.yml tests against Postgres 17"),
        ("Swatinem/rust-cache", "ci.yml caches cargo"),
        ("check-config.sh", "ci.yml runs the config checks"),
    ):
        check(needle in raw, rule)
    check("on" in ci and "workflow_call" in triggers, "ci.yml can be called by deploy.yml")
    config = (ci.get("jobs") or {}).get("config") or {}
    for tool in ("actionlint", "shellcheck"):
        tool_is_pinned(config, tool)
    uses_are_pinned("ci.yml", ci)
    no_secrets_in_scripts("ci.yml", ci)


def check_deploy():
    deploy = load(".github/workflows/deploy.yml")
    if deploy is None:
        return
    triggers = deploy.get("on") or {}
    check(set(triggers) == {"push"}, "deploy.yml triggers only on push")
    check(
        (triggers.get("push") or {}).get("branches") == ["main"],
        "deploy.yml pushes: branches [main] only",
    )
    check(
        deploy.get("permissions") == {"contents": "read"},
        "deploy.yml: default permissions contents: read",
    )
    concurrency = deploy.get("concurrency") or {}
    check(bool(concurrency.get("group")), "deploy.yml has a concurrency group")
    check(
        concurrency.get("cancel-in-progress") is False,
        "deploy.yml never cancels a running deploy",
    )

    jobs = deploy.get("jobs") or {}
    check(
        jobs.get("test", {}).get("uses") == "./.github/workflows/ci.yml",
        "deploy.yml reuses ci.yml as its test job",
    )
    build = jobs.get("build-and-push", {})
    check(build.get("needs") == "test", "build-and-push needs test")
    check(build.get("runs-on") == "ubuntu-24.04-arm", "the image builds on native arm64")
    check(
        build.get("permissions") == {"contents": "read", "packages": "write"},
        "build-and-push alone gets packages: write",
    )
    for name, job in jobs.items():
        if name != "build-and-push":
            check(
                "packages" not in (job.get("permissions") or {}),
                f"job {name} has no packages permission",
            )
    build_raw = yaml.safe_dump(build)
    for needle, rule in (
        ("docker/login-action", "build-and-push logs in to GHCR"),
        ("docker/build-push-action", "build-and-push uses build-push-action"),
        ("type=gha", "build-and-push caches layers in GitHub Actions"),
        ("ghcr.io/${{ github.repository }}:${{ github.sha }}", "image tagged with the sha"),
        ("ghcr.io/${{ github.repository }}:main", "image tagged main"),
        ("secrets.GITHUB_TOKEN", "GHCR login uses GITHUB_TOKEN"),
    ):
        check(needle in build_raw, rule)

    job = jobs.get("deploy", {})
    check(job.get("needs") == "build-and-push", "deploy needs build-and-push")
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
    used = set(re.findall(r"secrets\.([A-Z_]+)", text(".github/workflows/deploy.yml")))
    check(
        used - {"GITHUB_TOKEN"} == DEPLOY_SECRETS,
        f"deploy.yml uses exactly the documented secrets (got {sorted(used)})",
    )
    for secret in ("DEPLOY_USER", "DEPLOY_HOST", "DEPLOY_SSH_KEY", "DEPLOY_KNOWN_HOSTS"):
        check(
            any(
                (s.get("env") or {}).get(secret) == "${{ secrets.%s }}" % secret
                for s in steps
            ),
            f"{secret} reaches the script through env:",
        )
    uses_are_pinned("deploy.yml", deploy)
    no_secrets_in_scripts("deploy.yml", deploy)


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
    ignored = text(".dockerignore").split()
    for entry in ("target", ".git", ".env", "data"):
        check(any(line.strip("/") == entry for line in ignored), f".dockerignore excludes {entry}")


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


def main():
    check_compose()
    check_ci()
    check_deploy()
    check_docker()
    check_env_example()
    for rule in failures:
        print(f"FAIL: {rule}")
    if failures:
        print(f"{len(failures)} config check(s) failed")
        return 1
    print("config policy checks passed")
    return 0


if __name__ == "__main__":
    sys.exit(main())
