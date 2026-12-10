#!/usr/bin/env bash
set -euo pipefail

output=${1:?Usage: bash scripts/package_hspell_sources.sh OUTPUT.tar.gz}
root=$(CDPATH= cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
if [[ -d "$output" ]]; then
    echo "Cannot replace directory $output with the archive." >&2
    exit 1
fi
stage=$(mktemp -d "$(dirname "$output")/.recast-hspell.XXXXXXXX")
trap 'rm -rf "$stage"' EXIT
trap 'exit 1' HUP INT TERM
sources="$stage/sources"
mkdir "$sources"

download() {
    curl --fail --silent --show-error --location --retry 3 --max-time 60 \
        --output "$sources/$2" "$1"
    printf '%s  %s\n' "$3" "$2" >> "$sources/SHA256SUMS"
}

hspell=https://hspell.sourceforge.net
ubuntu=https://archive.ubuntu.com/ubuntu/pool/universe/h/hspell
libreoffice=https://raw.githubusercontent.com/LibreOffice/dictionaries/b47ce35a6acd746b539143949b677c554812c415/he_IL

download "$hspell/hspell-1.4.tar.gz" hspell-1.4.tar.gz \
    7310f5d58740d21d6d215c1179658602ef7da97a816bc1497c8764be97aabea3
download "$hspell/hspell-1.4.tar.gz.sig" hspell-1.4.tar.gz.sig \
    2ac64e6fb2f3f77d00d76efebb2b1b838b19a02503ffc3f54ff03005d6c9969e
download "$ubuntu/hspell_1.4-2.dsc" hspell_1.4-2.dsc \
    8725827d14d331595c9aa74949fca9bb1fc6b660bff81ce12cb1571f86174648
download "$ubuntu/hspell_1.4-2.debian.tar.xz" hspell_1.4-2.debian.tar.xz \
    92eb31055f5cf487cb455657a1f08a55350b46f0f30e51a50e19a833fb6039cb
download "$libreoffice/he_IL.dic" he_IL.dic \
    5f5331f90ed775bd527f6fb7ad1ead9a1b7d8ce46ad640c2387d9d1dc91d3058
download "$libreoffice/he_IL.aff" he_IL.aff \
    6caf86b3a545be5614f135d33a48baa244a59aca43f051dda6173d5d9cbc7700
download "$libreoffice/README_he_IL.txt" README_he_IL.txt \
    3212469adc6113e77939c20de2c29b9cec6c917d0cae80f2554cac092198e682

(CDPATH= cd "$sources" && shasum -a 256 --check SHA256SUMS)
python3 "$root/scripts/verify_hebrew_sources.py" "$sources/he_IL.dic"
COPYFILE_DISABLE=1 tar -czf "$stage/archive.tar.gz" -C "$sources" .
mv -f "$stage/archive.tar.gz" "$output"
