#!/usr/bin/env bash
# Request a native Windows build for exactly the checked-out, pushed commit.
# No cross-compiler, Windows Qt SDK, or MXE on the Linux workstation.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
repo=jordanlegare/TheMatrix
mode=${1:---build}
[[ "$mode" == --check || "$mode" == --build ]] || { echo "Unknown mode: $mode" >&2; exit 2; }
command -v gh >/dev/null || { echo "Install GitHub CLI (gh) and run gh auth login." >&2; exit 1; }
gh auth status --hostname github.com
branch="$(git symbolic-ref --short HEAD)" || { echo "Check out a named, pushed branch." >&2; exit 1; }
commit="$(git rev-parse HEAD)"
[[ -z "$(git status --porcelain --untracked-files=no)" ]] || { echo "Commit and push tracked changes before requesting Windows CI." >&2; exit 1; }
remote="$(git ls-remote "https://github.com/$repo.git" "refs/heads/$branch" | cut -f1)"
[[ "$remote" == "$commit" ]] || { echo "Push $branch to $repo first (remote HEAD differs)." >&2; exit 1; }
gh workflow view qt-windows.yml --repo "$repo" >/dev/null
echo "GitHub Windows build ready: $repo $branch @ $commit"
if [[ "$mode" == --check ]]; then exit 0; fi
id="$(cat /proc/sys/kernel/random/uuid)"
echo "Requesting native Windows release for $commit ($id)"
gh workflow run qt-windows.yml --repo "$repo" --ref "$branch" -f "request_id=$id"
# The dispatch endpoint does not return a run ID. Match the unique request
# title AND exact commit, never simply download the latest run on a branch.
run=""
for ((attempt=0; attempt<90; attempt++)); do
    run="$(gh run list --repo "$repo" --workflow qt-windows.yml --branch "$branch" \
        --event workflow_dispatch --limit 30 --json databaseId,displayTitle,headSha \
        --jq ".[] | select(.displayTitle == \"Qt Windows desktop $id\" and .headSha == \"$commit\") | .databaseId")"
    if [[ "$run" =~ ^[0-9]+$ ]]; then break; fi
    run=""
    sleep 2
done
[[ -n "$run" ]] || { echo "Could not identify dispatched run; inspect GitHub Actions for request $id." >&2; exit 1; }
gh run watch "$run" --repo "$repo" --exit-status
target="$(realpath -m "${CARGO_TARGET_DIR:-$root/target}")"
mkdir -p "$target/dist"
stage="$(mktemp -d "$target/dist/.qt-windows.XXXXXX")"
trap 'rm -rf "$stage"' EXIT
gh run download "$run" --repo "$repo" --name release-windows-qt-x86_64 --dir "$stage"
shopt -s nullglob
installers=("$stage"/thematrix-qt-*-windows-x86_64-setup.exe)
[[ "${#installers[@]}" == 1 ]] || { echo "Expected exactly one installer in the artifact." >&2; exit 1; }
name="$(basename "${installers[0]}")"
[[ -f "$stage/$name.sha256" ]] || { echo "Installer checksum missing." >&2; exit 1; }
# Parse only the expected basename; do not trust an artifact-supplied path.
read -r hash filename < "$stage/$name.sha256"
filename="${filename%$'\r'}"
[[ "$hash" =~ ^[a-fA-F0-9]{64}$ && "$filename" == "$name" ]] || { echo "Invalid installer checksum." >&2; exit 1; }
(cd "$stage" && printf '%s  %s\n' "$hash" "$name" | sha256sum --check --strict -)
mv -f "$stage/$name" "$target/dist/$name"
printf '%s  %s\n' "$hash" "$name" > "$target/dist/$name.sha256"
echo "Windows installer: $target/dist/$name"
echo "Source commit: $commit; GitHub Actions run: $run"
