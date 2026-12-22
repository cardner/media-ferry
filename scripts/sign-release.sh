#!/bin/bash
# Signs a draft release, so that installed copies accept it as an update:
#
#   scripts/sign-release.sh v0.3.0
#
# Run it on your own computer once the release workflow has left its draft,
# then publish the draft on GitHub. It checks that the tag here and on GitHub
# are one commit of main, and that GitHub built every file from it, before it
# signs SHA256SUMS.txt, which names them all.
#
# It signs with the first key in src/release-keys.pub, through an SSH agent:
# 1Password's (Settings > Developer > SSH agent) when it is there, else the one
# in SSH_AUTH_SOCK. To use the backup key instead:
#
#   MEDIA_FERRY_SIGN_KEY=/Volumes/<stick>/media-ferry-backup scripts/sign-release.sh v0.3.0
#
# Needs: gh (signed in) and ssh-keygen.
set -euo pipefail

repo=cardner/media-ferry
sums=SHA256SUMS.txt
files=(install.sh install.ps1 media-ferry-macos.tar.gz media-ferry-windows-x64.zip)

die() { echo "Not signed: $1" >&2; exit 1; }

tag=${1:-}
[[ $tag =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "say which version, such as v0.3.0"
version=${tag#v}
cd "$(dirname "$0")/.."
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

echo "Checking the tag..."
git fetch --quiet origin main
commit=$(git rev-parse --verify --quiet "refs/tags/$tag^{commit}") ||
    die "there is no tag $tag here (git fetch --tags)"
there=$(git ls-remote origin "refs/tags/$tag" "refs/tags/$tag^{}" | tail -1 | cut -f1)
[ "$there" = "$commit" ] || die "$tag is another commit on GitHub (${there:-none})"
git merge-base --is-ancestor "$commit" origin/main || die "$tag is not on main"

# the keys as they were released: those are what the new version trusts
git show "$commit:src/release-keys.pub" >"$work/keys.pub"
grep '^ssh-ed25519 ' "$work/keys.pub" | sed 's/^/media-ferry /' >"$work/allowed" ||
    die "$tag has no keys in src/release-keys.pub"

draft=$(gh release view "$tag" --repo "$repo" --json isDraft --jq .isDraft) ||
    die "there is no release $tag"
[ "$draft" = true ] || die "$tag is published already"

echo "Downloading the draft..."
for name in "${files[@]}" "$sums"; do
    gh release download "$tag" --repo "$repo" --dir "$work/files" --pattern "$name" ||
        die "the draft has no $name"
done

echo "Checking that GitHub built it from ${commit:0:12}..."
[ "$(head -1 "$work/files/$sums")" = "# Media Ferry $version" ] ||
    die "$sums is not for $version"
listed=$(tail -n +2 "$work/files/$sums" | awk '{ print $2 }' | LC_ALL=C sort)
[ "$listed" = "$(printf '%s\n' "${files[@]}" | LC_ALL=C sort)" ] ||
    die "$sums lists other files: ${listed//$'\n'/ }"
(cd "$work/files" && tail -n +2 "$sums" | shasum -a 256 -c --quiet -) ||
    die "a file differs from its checksum"
for name in "${files[@]}" "$sums"; do
    gh attestation verify "$work/files/$name" --repo "$repo" \
        --signer-workflow "$repo/.github/workflows/release.yml" \
        --source-ref "refs/tags/$tag" --source-digest "$commit" \
        --deny-self-hosted-runners >/dev/null || die "GitHub does not vouch for $name"
done

echo
git --no-pager log -1 --format='  %h  %s%n  %an, %ad' "$commit"
cat "$work/files/$sums"
echo
read -r -p "Sign Media Ferry $version? Type yes: " answer
[ "$answer" = yes ] || die "you did not say yes"

if [ -n "${MEDIA_FERRY_SIGN_KEY:-}" ]; then
    key=$MEDIA_FERRY_SIGN_KEY
else
    key=$work/key.pub
    grep -m1 '^ssh-ed25519 ' "$work/keys.pub" >"$key"
    agent="$HOME/Library/Group Containers/2BUA8C4S2C.com.1password/t/agent.sock"
    if [ -S "$agent" ]; then export SSH_AUTH_SOCK=$agent; fi
fi
ssh-keygen -Y sign -f "$key" -n media-ferry "$work/files/$sums" ||
    die "the key could not be used. Is 1Password open, with its SSH agent on?"
ssh-keygen -Y verify -f "$work/allowed" -I media-ferry -n media-ferry \
    -s "$work/files/$sums.sig" <"$work/files/$sums" ||
    die "that key is not one Media Ferry $version trusts"

gh release upload "$tag" "$work/files/$sums.sig" --repo "$repo" --clobber
echo "Signed. Now publish it: https://github.com/$repo/releases"
