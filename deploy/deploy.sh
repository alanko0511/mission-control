#!/usr/bin/env bash
# EXAMPLE host-side deploy command for mission-control. Adapt the paths
# below (or set them in the environment) and install it on the app host as
# /usr/local/bin/deploy; the deploy user's SSH key runs it as a forced
# command. See docs/deployment.md.
#
# Accepts exactly one of (as arguments or in SSH_ORIGINAL_COMMAND):
#   deploy <sha>   pull and start the image built from <sha>: 40 lowercase hex
#                  characters, and the commit must be on origin/main
#   status         the deployed commit and `docker compose ps`
#   logs           the last 200 lines of the app's logs
#
# The request comes from CI over SSH and is treated as untrusted: anything
# else is refused before git or docker run.
#
# deploy: checks out <sha> in the repository checkout (so compose.yaml
# matches the image), pulls ghcr.io/...:<sha>, restarts the stack and waits
# for the app's health check. Database migrations run when the app starts.
# If the app does not become healthy, its logs are printed, the previously
# deployed commit is checked out and started again, and the command fails.
set -euo pipefail

# Git checkout of the repository; its compose.yaml is the one deployed.
MC_DIR=${MC_DIR:-/srv/mission-control}
# Host env file with the real values (secrets, BIND_IP, MC_SMB_*, ...).
MC_ENV_FILE=${MC_ENV_FILE:-/etc/mission-control/host.env}
# Where the deployed commit is recorded (for rollback and `status`).
MC_STATE_DIR=${MC_STATE_DIR:-/var/lib/mission-control}
MC_HEALTH_TIMEOUT=${MC_HEALTH_TIMEOUT:-180}
MC_HEALTH_INTERVAL=${MC_HEALTH_INTERVAL:-3}

usage() {
  echo "usage: deploy <40-character commit sha> | status | logs" >&2
  exit 2
}

log() { echo "deploy: $*" >&2; }

# Only compose.yaml: compose.override.yaml is for local development.
compose() {
  docker compose -f "$MC_DIR/compose.yaml" --env-file "$MC_ENV_FILE" "$@"
}

deployed_sha() {
  local sha
  sha=$(cat "$MC_STATE_DIR/current" 2>/dev/null || true)
  if [[ $sha =~ ^[0-9a-f]{40}$ ]]; then echo "$sha"; fi
}

# Start the stack at <sha> (compose.yaml from that commit, image tag <sha>).
start() {
  git -C "$MC_DIR" checkout --quiet --detach "$1"
  MC_IMAGE_TAG=$1 compose up -d
}

# Wait until the app container reports healthy; fail if it turns unhealthy
# or the timeout passes.
wait_healthy() {
  local deadline=$((SECONDS + MC_HEALTH_TIMEOUT)) container health
  while ((SECONDS < deadline)); do
    container=$(MC_IMAGE_TAG=$1 compose ps -q app)
    health=$(docker inspect -f '{{.State.Health.Status}}' "$container" 2>/dev/null || echo missing)
    case $health in
      healthy) return 0 ;;
      unhealthy) log "the app is unhealthy"; return 1 ;;
    esac
    sleep "$MC_HEALTH_INTERVAL"
  done
  log "the app did not become healthy within ${MC_HEALTH_TIMEOUT}s"
  return 1
}

deploy() {
  local sha=$1 previous
  mkdir -p "$MC_STATE_DIR"
  exec 9>"$MC_STATE_DIR/lock"
  flock -n 9 || { log "another deploy is running"; exit 4; }

  git -C "$MC_DIR" fetch --quiet origin main
  if ! git -C "$MC_DIR" merge-base --is-ancestor "$sha" origin/main 2>/dev/null; then
    log "refusing $sha: not on origin/main"
    exit 3
  fi

  previous=$(deployed_sha)
  git -C "$MC_DIR" checkout --quiet --detach "$sha"
  if ! MC_IMAGE_TAG=$sha compose pull app; then
    log "cannot pull the image for $sha"
    [[ -n $previous ]] && git -C "$MC_DIR" checkout --quiet --detach "$previous"
    exit 1
  fi
  MC_IMAGE_TAG=$sha compose up -d
  if wait_healthy "$sha"; then
    echo "$sha" >"$MC_STATE_DIR/current"
    echo "deployed $sha"
    return 0
  fi

  MC_IMAGE_TAG=$sha compose logs --no-color --tail 100 app >&2 || true
  if [[ -z $previous ]]; then
    log "no previous version to roll back to"
    exit 1
  fi
  log "rolling back to $previous"
  start "$previous"
  if wait_healthy "$previous"; then
    log "rolled back to $previous"
  else
    log "the rollback to $previous is not healthy either"
  fi
  exit 1
}

if (($#)); then
  request="$*"
else
  request=${SSH_ORIGINAL_COMMAND:-}
fi

if [[ $request =~ ^deploy\ ([0-9a-f]{40})$ ]]; then
  deploy "${BASH_REMATCH[1]}"
elif [[ $request == status ]]; then
  echo "deployed: $(deployed_sha)"
  MC_IMAGE_TAG=$(deployed_sha) compose ps
elif [[ $request == logs ]]; then
  MC_IMAGE_TAG=$(deployed_sha) compose logs --no-color --tail 200 app
else
  usage
fi
