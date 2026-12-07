# VineMix releases

Download the Windows Setup or standalone EXE from the
[latest release](https://github.com/acoyeen/vine-mix/releases/latest).
VineMix 0.6 and later run on Rust. Installed copies update from
**Settings → Check for updates**, or download updates automatically when
**Settings → Automatically download updates** is on.

| Version | Release notes and downloads | Highlights |
| --- | --- | --- |
| **0.6.3** | [GitHub release](https://github.com/acoyeen/vine-mix/releases/tag/v0.6.3) · [Detailed notes](releases/0.6.3.md) | Direct listening outputs kept out of screen shares, automatic update downloads, RNNoise as the only denoiser and audio, update and interface fixes. |
| **0.6.2** | [GitHub release](https://github.com/acoyeen/vine-mix/releases/tag/v0.6.2) · [Detailed notes](releases/0.6.2.md) | Standalone updates replace a launcher marked Read-only. |
| **0.6.1** | [GitHub release](https://github.com/acoyeen/vine-mix/releases/tag/v0.6.1) · [Detailed notes](releases/0.6.1.md) | Device visibility filters inside Settings and an unobstructed minimap. |
| **0.6.0** | [GitHub release](https://github.com/acoyeen/vine-mix/releases/tag/v0.6.0) · [Detailed notes](releases/0.6.0.md) | The desktop, audio engine and standalone launcher move to Rust. |

## Earlier versions

Downloads for versions before 0.6 are retired. Their release pages, tags and
notes remain for history: [0.5.0 Beta](releases/0.5.0-beta.md),
[0.4.0 Beta](releases/0.4.0-beta.md) and 0.3.0 Beta
[1](releases/0.3.0-beta.1.md), [2](releases/0.3.0-beta.2.md),
[3](releases/0.3.0-beta.3.md), [4](releases/0.3.0-beta.4.md) and
[5](releases/0.3.0-beta.5.md). The [0.4.0 release record](RELEASE_0.4.0_BETA.md)
covers the earlier retirement of the Beta 1–5 downloads.

Upgrade an older installation to the latest release. 0.5 and corrected 0.4.0
installations can use **Settings → Check for updates**. For Beta 1–6 and the
original 0.4.0 build, wait for **Saved**, choose **Quit VineMix**, then run the
latest Setup in the existing installation folder, or replace the standalone EXE
at its original path. Do not uninstall first, and no intermediate version is
needed. See [installation and updates](INSTALLATION_AND_UPDATES.md).

Each release includes `SHA256SUMS.txt` and signed
`VineMix-<version>-Updates.json`, which binds the executable versions, names,
lengths and hashes. The project update signature is separate from Windows
Authenticode signing. Known issues and unperformed hardware checks are listed
with the affected version.

The original code is [MIT licensed](../LICENSE). Fonts, libraries, runtimes and
optional audio drivers retain their own notices and terms. Each release's
source ZIP is the exact tagged source.
