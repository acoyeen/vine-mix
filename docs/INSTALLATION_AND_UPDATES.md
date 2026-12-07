# VineMix installation and updates

VineMix runs on Windows 11 x64. Download the installer or standalone
executable, source and checksums from [GitHub Releases](https://github.com/acoyeen/vine-mix/releases).

## Standalone updates from 0.6.0 or 0.6.1

Open **Settings → Check for updates**, then select **Download update** and **Install and restart**. The current launcher must be in a writable folder. If you copied it from read-only media, right-click the **VineMix executable** in File Explorer, select **Properties**, clear **Read-only**, and select **Apply** before updating. This one-time step lets the older updater replace the launcher itself.

If the previous attempt already stopped at “The standalone application could not be replaced,” clear **Read-only** on the same executable and reopen it. Choose **Yes** if VineMix offers to resume recovery. Keep the saved workspace and update backup in place. Starting with 0.6.2, the standalone updater handles this attribute during installation.

## Upgrading from 0.6.0 to 0.6.1

Open **Settings → Check for updates**, download the update and select **Install and restart** when you can pause audio. Setup completed this path in Windows 11 qualification.

For a 0.6.0 standalone installation reporting **“The standalone application could not be replaced,”** first follow the [Read-only recovery steps above](#standalone-updates-from-060-or-061). If manual replacement is needed, download the [0.6.1 standalone release](https://github.com/acoyeen/vine-mix/releases/tag/v0.6.1), quit VineMix from Settings or the tray if it is running, and replace the launcher in its original folder, retaining its filename. Open it in File Explorer. If VineMix asks whether to resume the interrupted update, choose **Yes**. VineMix will finish the update and reopen your saved workspace.

## Upgrading from 0.5 to 0.6

In 0.5, open **Settings → Check for updates**. When 0.6 is offered, select
**Download update**. Wait for your workspace to show **Saved**, then choose
**Install and restart** when you can pause audio. Setup users keep their
installation and shortcuts. Standalone users keep their launcher path.
Both editions use the existing workspace and device assignments. Check
your listening and virtual outputs after the restart.

If 0.5 reports **“The audio engine closed its control connection”**, it can
cancel the update before replacing any files. Wait for **Saved**, then choose
**Quit VineMix** from Settings or the tray. Download your matching 0.6 package
from the [release page](https://github.com/acoyeen/vine-mix/releases/tag/v0.6.0).
Run Setup in its existing installation folder, or replace your standalone
launcher at its original path. Reopen VineMix and check your routes.

Start the desktop normally from its shortcut or launcher. On 0.6.0,
running as administrator can make Windows assign the engine connection
to the Administrators group. The desktop then refuses the connection.
Quit the elevated copy and reopen VineMix as your usual Windows user.

If the release service is unavailable, use the matching package from the
published release. Quit VineMix first. Run Setup in its existing folder or
replace the standalone launcher, according to how you currently run VineMix.
Working virtual audio drivers can stay installed.

## Packages and files

**Upgrading from Beta 1–6 or the original, uncorrected 0.4.0 build:** older
updaters can roll back because of metadata or process-identity defects.
Corrected 0.4.0 installations can use the in-app update. For a manual upgrade,
wait for Saved, choose **Quit VineMix**,
then run the newer Setup using the existing folder. Do not uninstall first.
Standalone users should quit and replace their launcher with the matching standalone download.
Keep optional drivers unchanged if they already work. Intermediate betas are not
required. See the [update investigation](https://github.com/acoyeen/vine-mix/blob/272f0b78a3fb76b9e66a2807244b5a28044725b1/docs/UPDATE_INVESTIGATION_2026-10-24.md).

The Windows 11 x64 Setup installs the matched desktop and engine together under
`%LOCALAPPDATA%\Programs\VineMix`, creates shortcuts, and registers an uninstall
entry. The single standalone EXE prepares its bundled runtime files automatically
without registering an application installation. The 0.6 builds include the Rust engine and third-party notices.

Both launch the same app and use `%LOCALAPPDATA%\VineMix` for workspace,
preferences, backups and logs. They coordinate one desktop and engine session for
the Windows user. Opening another copy should activate the current desktop rather
than run a competing mixer. The app normalizes startup through the Windows shell
before loading settings or starting an engine, including a launch inherited from
a packaged tool. This prevents redirected AppData from selecting a different
personal workspace.

At first launch, existing AudioMixer data is copied to the new data directory
without deleting its sources. A journal makes interrupted copying restartable;
conflicting legacy copies require a deliberate source choice. An existing VineMix
workspace takes precedence. A malformed or missing established workspace requires
visible recovery before normal editing and audio starts. Recovery archives the
originals before restoring a backup or creating the muted starter.

## Optional drivers

The 0.5.0 Beta installer selects both missing eligible drivers by
default, labels their Virtual input/output roles and runs VAC Lite before
VB-CABLE. Separate vendor consent remains required, and restart guidance says
to finish VineMix Setup first. Clear either selection if you do not need the driver.

Setup detects VB-CABLE and VAC by their driver/package identities, including
installed but disabled or nonpresent devices. It offers original vendor setup
only for confirmed missing packages, with separate acceptance and usage terms.
Driver installation can require elevation and a restart. Setup does not remove
shared audio drivers during app uninstall. The standalone EXE requires separate
driver installation for virtual routes. Physical microphone and listening routes
do not require these virtual drivers.

VB-Audio bundling permission has been obtained for the current integrated flow.
VAC Lite still carries private-home/non-income usage restrictions. Preserve the
complete original vendor packages and their notices; see
[distribution conditions](DISTRIBUTION.md) and [installer implementation](../installer/README.md).

## Manual updates and removal

Updating from 0.4.0 preserves existing workspaces. A workspace edited with
0.5.0-only nodes, ports or lower zoom may not load in an older app. Unsupported
data enters recovery without being rewritten; do not choose Start fresh to work
around a downgrade. Reinstall the newer version or deliberately restore a
compatible backup.

Use **Quit VineMix** at the bottom of Settings or from the tray. It saves first
and offers retry/recovery/cancel choices if that save fails. Closing the main
window only hides it and leaves audio running. Run the newer supplied Setup, or
open the newer standalone EXE after the older copy quits. Do not combine payload
files from separate versions or force replacement while a target is in use.

Setup repairs or upgrades its application files while retaining personal data.
Uninstall removes its owned application files and shortcuts, retaining workspace,
preferences, backups, logs and shared drivers. Unknown user files are not owned
by the installer. Start-at-login is an app preference and should only be removed
when its value belongs to the removed copy.

The current app, helper and Setup are not Windows Authenticode signed. Verified
vendor driver signatures do not sign or certify VineMix. Signing, package
checksums, clean-machine installation and audible reliability are separate
qualification checks. Follow only checksums supplied for the exact beta file;
historical installer hashes do not describe the current package.

## In-app updates

In the development build, turn on **Settings → Automatically download updates**
to check on a foreground cold start and daily while VineMix is running. This
option defaults to off. Existing check-only preferences continue to discover
releases until you opt into downloads. You can also check and download manually
in **Settings → Check for updates**.

When the download passes verification, **Restart to update** appears beside the
layout lock in the header. Choose it when you can briefly pause audio. You can
keep working and return to the button after reopening VineMix. The Updates
window shows the version, download progress and check result.

Opening the desktop after quitting shows the VineMix logo during engine and
workspace startup. Reopening an existing desktop from the tray returns directly
to the mixer. A slow update service leaves audio startup free to proceed.

**Download update** verifies signed release metadata and the exact package hash
while the current session remains available. **Install and restart** first saves
pending edits and confirms the physical workspace, then stops the verified
engine cooperatively. The worker retains recovery files, installs the matching
format and reopens the saved workspace. Audio pauses during installation.

A successful restart requires the expected version, workspace identity and
advancing engine frames. A safe rollback reopens the previous application;
ambiguous or interrupted replacement can require manual repair. The updater
never restores an older workspace over newer data. See [worker recovery limits](UPDATE_WORKER.md).

Old update files are tidied after an ordinary start, once the engine is
connected. The most recent finished update is always kept, and other finished
updates for 30 days, under `%LOCALAPPDATA%\VineMix\updates`. Downloads that no
restart offer points to go after a day. The standalone build's runtime caches
of other releases go once nothing has started from them for 30 days. An
unfinished update, one that needs manual repair, and anything in use is never
removed.

The project signature authenticates update metadata and package hashes; it is
separate from Windows Authenticode signing. If the update service is unavailable,
retry later or use the matching GitHub release for a manual update. The client
never contains a repository credential.

[Release testing](../TESTING.md) describes the checks for each distribution. Component fixtures do not prove the complete delivered upgrade and
rollback flow. [Earlier design notes](https://github.com/acoyeen/vine-mix/blob/272f0b78a3fb76b9e66a2807244b5a28044725b1/docs/INSTALLATION_UPDATE_DESIGN_HISTORY.md)
remain historical research, not current installation instructions.
