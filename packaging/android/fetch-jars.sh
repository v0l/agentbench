#!/usr/bin/env bash
set -euo pipefail
LIST=${1:?usage: fetch-jars.sh <sha256 list> <folder>}
MAVEN=${2:?usage: fetch-jars.sh <sha256 list> <folder>}

matches() { echo "$1  $2" | sha256sum -c --status 2>/dev/null; }

fetch() {
    local sum=$1 path=$2 file=$MAVEN/$2 url
    local urls=("https://$path")
    case "$path" in
        repo1.maven.org/*) urls+=("https://maven-central.storage-download.googleapis.com/${path#repo1.maven.org/}") ;;
    esac
    mkdir -p "$(dirname "$file")"
    for url in "${urls[@]}"; do
        if ! curl -fsSL --retry 3 -o "$file.part" "$url"; then
            echo "could not fetch $url" >&2
        elif ! matches "$sum" "$file.part"; then
            echo "wrong sha256 from $url" >&2
        else
            mv "$file.part" "$file"
            echo "fetched $url"
            return 0
        fi
        rm -f "$file.part"
    done
    return 1
}

while read -r sum path; do
    matches "$sum" "$MAVEN/$path" || fetch "$sum" "$path"
done < "$LIST"
