#!/bin/bash
# List what a promote would change in production, changing nothing.
#
#   scripts/promote-plan.sh [apps]            # apps: all (default) or a comma list
#   scripts/promote-plan.sh [apps] --matrix   # promote.yml: also write the job matrix
#
# (Copied from mingo's scripts/promote-plan.sh.) Reads the image registry directly (the packages are public), so it takes
# seconds and runs the same on a laptop and in promote.yml. For each app it
# compares the image tagged :staging with the one tagged :production
# (:latest stands in until an app has a :production tag) and prints one line.
#
# This table is the one list of apps a promote knows: app, image, dokku app.
PREFIX="vthunder"
TABLE="
dulybound dulybound-app/dulybound dulybound-app
"

set -euo pipefail
apps="all"; matrix=false
for a in "$@"; do
  case "$a" in --matrix) matrix=true ;; "") ;; *) apps="$a" ;; esac
done

ACCEPT="application/vnd.oci.image.index.v1+json, application/vnd.docker.distribution.manifest.list.v2+json, application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.v2+json"
token=""; repo=""
reg() { curl -fsSL -H "Authorization: Bearer $token" -H "Accept: $ACCEPT" "$@"; }
# The digest a tag points at, or nothing when the tag does not exist.
digest() {
  reg -I "https://ghcr.io/v2/$repo/manifests/$1" 2>/dev/null \
    | tr -d '\r' | awk 'tolower($1)=="docker-content-digest:" {print $2}' | tail -1 || true
}
# The commit an image was built from (its revision label), 12 characters.
rev() {
  local m cfg
  m="$(reg "https://ghcr.io/v2/$repo/manifests/$1")" || return 0
  if echo "$m" | jq -e '.manifests' >/dev/null 2>&1; then
    local d
    d="$(echo "$m" | jq -r '[.manifests[] | select(.platform.os=="linux")][0].digest // empty')"
    [ -n "$d" ] || return 0
    m="$(reg "https://ghcr.io/v2/$repo/manifests/$d")" || return 0
  fi
  cfg="$(echo "$m" | jq -r '.config.digest // empty')"
  [ -n "$cfg" ] || return 0
  reg "https://ghcr.io/v2/$repo/blobs/$cfg" 2>/dev/null \
    | jq -r '.config.Labels["org.opencontainers.image.revision"] // empty' | cut -c1-12 || true
}

include="[]"
known=""
while read -r app image dokku; do
  [ -n "$app" ] || continue
  known="$known $app"
  case ",$apps," in *,all,*|*",$app,"*) ;; *) continue ;; esac
  repo="$PREFIX/$image"
  token="$(curl -fsS "https://ghcr.io/token?scope=repository:$repo:pull" | jq -r .token)"
  staged="$(digest staging)"
  if [ -z "$staged" ]; then echo "$app: nothing staged"; continue; fi
  prod="$(digest production)"
  [ -n "$prod" ] || prod="$(digest latest)"
  if [ "$staged" = "$prod" ]; then echo "$app: production already runs what is staged"; continue; fi
  from="unknown"; [ -z "$prod" ] || from="$(rev "$prod")"
  to="$(rev "$staged")"
  echo "$app: ${from:-unlabelled} -> ${to:-unlabelled} ($staged)"
  include="$(echo "$include" | jq -c --arg app "$app" --arg image "ghcr.io/$repo" --arg dokku "$dokku" --arg digest "$staged" \
    '. + [{app: $app, image: $image, dokku: $dokku, digest: $digest}]')"
done <<< "$TABLE"

# A name that is not in the table is a typo, not "nothing to do".
if [ "$apps" != all ]; then
  for want in ${apps//,/ }; do
    case " $known " in *" $want "*) ;; *) echo "$want: not an app (known:$known)" >&2; exit 1 ;; esac
  done
fi

if $matrix; then
  out="${GITHUB_OUTPUT:-/dev/stdout}"
  echo "matrix={\"include\":$include}" >> "$out"
  if [ "$include" = "[]" ]; then echo "any=false" >> "$out"; else echo "any=true" >> "$out"; fi
fi
