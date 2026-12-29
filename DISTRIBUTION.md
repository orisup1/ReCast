# Distributing ReCast

Use GitHub Releases for the current app. The existing
[Binaries workflow](.github/workflows/binaries.yml) tests all three platforms,
builds the downloads, and stages them with SHA-256 checksums. Creating a draft
release is a separate workflow option. Users do not need Rust or separate
dictionary files.

## Release steps

1. Set the new version in `Cargo.toml` and update `Cargo.lock` with `cargo check`.
   Update [RELEASE-NOTES.md](RELEASE-NOTES.md), then commit and push the candidate.
   Use a new version for every published release.
2. In GitHub, open **Actions > Binaries > Run workflow**. Select the candidate
   branch, leave **tag** empty to use `v<Cargo.toml version>`, and keep
   **Build only** enabled. An explicit tag must match the crate version.
3. Download and extract the `recast-<tag>-downloads` workflow artifact. Verify
   the checksums. GitHub's artifact ZIP strips executable permissions. Use
   `chmod u+x recastLinux` on Linux or `chmod u+x recastMac` to test the macOS
   command-line download. `ReCast.app.zip` preserves its own executable permissions.
   Run the [native acceptance checks](tests/native-ui.md) on clean accounts or
   machines. Cover first launch, correction, undo, completion, and start at login
   on every platform. Record which OS versions and editors you tested.
4. Configure the signing credentials below. Run Binaries from the candidate
   commit with `build_only` disabled and `draft` enabled.
   An existing tag must point to that same commit. Review the draft notes,
   verify the final signed downloads on clean systems, and publish the draft.
   GitHub documents
   [creating and publishing releases](https://docs.github.com/en/repositories/releasing-projects-on-github/managing-releases-in-a-repository).

An authenticated GitHub CLI can start a build-only run:

```sh
gh workflow run binaries.yml --ref main -F build_only=true
```

Use the candidate branch if it differs from `main`. To create the draft, use
`-F build_only=false -F draft=true` in place of `-F build_only=true`. A
same-commit draft rerun refreshes its downloads and preserves edited release
notes. Published releases are locked against replacement by this workflow.

## 0.11.0 candidate verification

Local checks ran on Apple Silicon with macOS 14.8.9 on 2026-12-29. The
[backend audit](BACKEND-AUDIT.md) records the earlier paired measurements.
Use the candidate commit and locked dependencies to repeat the host checks.

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo test --locked --release
RECAST_DICTIONARY_SHARD=0/64 cargo test --locked --release --bin recast -- \
  --ignored --test-threads=1 --nocapture
python3 -m unittest discover -s scripts -p 'test_*.py'
node scripts/test_gnome_extension.cjs
node scripts/test_native_editing.cjs
cargo audit --deny yanked
actionlint
```

- Each Rust profile passed 631 unit tests, 17 CLI tests and the macOS
  main-thread and worker input-source checks. The Intel release suite
  also passed under Rosetta. All 27 opt-in tests passed in release mode
  on Apple Silicon, including three million spelling alignment comparisons,
  two million structured previews and 1,843,200 simulated key presses.
  The ten supplemental typing schedules for seeds 2901–2910 passed.
- All 74 Python tests, the GNOME protocol checks and ten native editing
  fixture checks passed. An isolated local harness exercised ten offscreen
  configurations of the macOS controls, Linux settings and terminal views.
  The harness used simulated permissions and focus.
- Clippy passed with warnings denied on both Mac architectures, Linux x64
  and Windows x64. All four optimized binaries linked. Local cross-builds
  used Zig cc for Linux and MinGW for Windows. Zig ignored a deprecated
  linker optimization setting. The Windows version resource matched 0.11.0.
- The extracted universal Mac app passed strict ad-hoc signature checks,
  architecture, version, notices and correction checks. Both architectures
  reported the release version. In each of three trials, eight concurrent
  exports to the same new directory produced one complete copy with private
  permissions and no leftover staging directories. The GNOME ZIP passed its integrity test.
  The source check verified 516,174 Hebrew entries and the checksums of
  seven upstream files.

### Correction results

Dictionary shard `0/64` reproduced 19 mismatches before the fixes and zero
afterward. Both runs sampled 14,126 entries. The simulator could not type 32
of them. In 70,475 cases the candidate recovered 13,960 opposite-layout
words and left 134 ambiguous inputs unchanged. This checks one shard only.
Both title-case name panels passed, preserving 60 development names and
50 further names. The separate typo and insertion probes still had 4 of
34 and 30 of 200 mismatches respectively.

The three Omega panels preserved all 90 clean examples and corrected 86 of
90 typos automatically. The intended choices for `הספררים`, `התכניית`,
`משיממה` and `מקששים` remain available through manual suggestions. The
separate frozen evaluation preserved 96 clean examples and recorded 50
correct repairs, three wrong and nine missed. The Moonshot panel preserved
51 clean examples and recorded 24 correct repairs, one wrong and three
missed. These are regression samples. Actual typing accuracy varies.

### Publication checks

The RustSec database at `488409539` reported no vulnerabilities or yanked
versions. Four notices remained. The Linux UI uses the unmaintained
`ttf-parser` through its font stack. The lockfile also contains `paste` and
`proc-macro-error` (unmaintained) and `glib` (unsoundness notice). Those
three were absent from `cargo tree --locked --target TARGET --edges normal,build`
on all four targets above and on Windows MSVC x64. Recheck against a current
database before shipping.

The local builds are for testing. Run the native Binaries workflow and the
[desktop checklist](tests/native-ui.md), including the
[two-field Linux trial](tests/native-ui.md#two-field-focus-changes-on-hyprland).
This host had no usable live focus queries, Windows desktop or Linux
compositor. Live editing, login integration, clean-account permissions and
the Windows installer fixture still require native checks. Complete the
[bundled data review](#bundled-data), publisher signing and notarization
before public distribution.

## Bundled data

The original Hebrew dictionary comes from LibreOffice's Hspell 1.4 word list.
ReCast retains the full Hebrew lexicon. The
[Hspell notice](licenses/hspell.txt) records the upstream sources, AGPL terms,
and changes. The [FrequencyWords](licenses/frequencywords.txt) and
[Wiktionary](licenses/hebrew-wiktionary.txt) portions carry CC BY-SA 4.0 terms.

Confirm the terms for distributing these portions together in the embedded
dictionary before publishing release binaries. If relying on the AGPL for binary
distribution, review its corresponding-source provisions and the scope of
the covered work. Creative Commons lists GPLv3 one-way compatibility for
BY-SA 4.0 adaptations. Review any proposed combination under the AGPL's own
GPLv3 provision separately. [GNU AGPL v3](https://www.gnu.org/licenses/agpl-3.0.html)
and [Creative Commons compatible licenses](https://creativecommons.org/compatible-licenses/).

Keep the release's exact ReCast source archive available beside its binaries.
The workflow also packages the checksum-verified Hspell generator sources,
Debian packaging inputs, and pinned LibreOffice dictionary files identified in
the Hspell notice. To stage the same upstream materials locally, run
`bash scripts/package_hspell_sources.sh target/hspell-1.4-source-materials.tar.gz`
with a `target` directory present.

## Downloads and setup

| Download | Users |
| --- | --- |
| `ReCast.app.zip` | macOS, Intel and Apple Silicon; extract and move to `/Applications` |
| `recastMac` | macOS command-line or service use, both architectures |
| `ReCast.exe` | Windows x86-64; portable tray app |
| `recastLinux` | Linux x86-64; executable download |
| `recast@orisupino.shell-extension.zip` | GNOME Wayland live keyboard-layout integration |
| `recast-<tag>-source.tar.gz` | Source archive from the commit used to build the binaries |
| `hspell-1.4-source-materials.tar.gz` | Pinned Hebrew dictionary and upstream generator sources |
| `LICENSES.txt` | Application and bundled dictionary notices; also inside the macOS app |
| `SHA256SUMS` | Checksums for all downloads |

All platforms need English and Hebrew keyboards. macOS users grant Accessibility
access through setup. Linux users need `evdev`/`uinput` access; the README describes
the input group and source-based service installation. The Linux binary is built
on Ubuntu 24.04. Test it on the oldest distribution you plan to support. The
[Linux integration guide](integrations/README.md) covers the compositor and
accessibility requirements. This release path distributes portable downloads.

## Signing credentials

Configure repository **Settings > Secrets and variables > Actions** before
producing signed downloads for public distribution. Without credentials,
the workflow produces ad-hoc-signed macOS and unsigned Windows artifacts.

For macOS, use a Developer ID Application certificate and notarize the app.
The workflow staples the app's ticket. The standalone `recastMac` binary
uses an online ticket.
Apple documents [notarization before distribution](https://developer.apple.com/documentation/security/notarizing-macos-software-before-distribution).
The existing workflow reads:

- `MACOS_CERTIFICATE`: Base64-encoded `.p12` certificate and private key.
- `MACOS_CERTIFICATE_PASSWORD`: Password protecting that export.
- `KEYCHAIN_PASSWORD`: Password for the temporary CI signing keychain.
- `MACOS_SIGNING_IDENTITY`: Full Developer ID Application signing identity.
- `APPLE_ID`, `APPLE_TEAM_ID`, `APPLE_APP_PASSWORD`: Notarization credentials;
  the password is an Apple app-specific password.

For Windows, the current workflow imports an exportable PFX and applies an
Authenticode signature with a timestamp:

- `WINDOWS_CERTIFICATE`: Base64-encoded `.pfx` certificate and private key.
- `WINDOWS_CERTIFICATE_PASSWORD`: Password protecting that export.

Hardware-backed or hosted signing services need their own workflow integration.
Signing identifies the publisher; a new signed Windows release can still trigger
SmartScreen until it gains reputation. See Microsoft's
[SmartScreen guidance](https://learn.microsoft.com/windows/apps/package-and-deploy/smartscreen-reputation).

Installers and package-manager listings can follow once this download-and-setup
path is verified. They are not required to distribute the existing app.
