# VineMix known issues

Reviewed 26 November 2026 against the local 0.6.2 release tag and the personal development checkout at `a6c5da0`, including its pending changes. The desktop, audio engine and Setup helper use Rust. The pre-0.6 C#/WPF and C++ records describe earlier releases, parity tests and upgrades from those versions. [Release history](../CHANGELOG.md) · [Rust architecture](RUST_BUILD.md) · [Release qualification](../TESTING.md)

## What still needs attention

| Area | Current evidence | Next check |
| --- | --- | --- |
| Sign-in entry [ISSUE-065](#issue-065) | Defender quarantined the 0.6.0 desktop for persistence behaviour. The desktop now changes its sign-in entry only from Settings, in source. | Verify a corrected installation and seek the vendor's classification. |
| Voice chat [ISSUE-064](#issue-064) | Listeners reported hearing the microphone twice. The cause is unknown. | Compare the raw microphone and the Virtual output during the same utterance. |
| Screen sharing [ISSUE-063](#issue-063) | Whole-system capture reproduced a second copy. Direct Listening output suppressed that path on one device in a development build. | Check audible playback and a real whole-screen share. |
| Automatic updates [ISSUE-007](#issue-007) | The 0.6.2 setting enables discovery. Development mode can promise a check it skips. | Compare the visible result in packaged and isolated sessions. |
| Setup [ISSUE-062](#issue-062) | Restoring the missing installer record passed the ownership check on the affected installation. | Verify a complete update on that installation. |
| Returning devices [ISSUE-044](#issue-044) | Shared identity matching fixes the stale row when the endpoint can be identified. | Capture a physical disconnect/reconnect trace. |
| Graph access [ISSUE-003](#issue-003) and navigation [ISSUE-005](#issue-005) | Keyboard and zoom improvements shipped. Physical pointer/DPI and assistive-technology coverage remain incomplete. | Exercise a dense graph with pointer-only input, keyboard and a screen reader. |
| Capacity [ISSUE-027](#issue-027) and [ISSUE-030](#issue-030) | The extreme timing figures came from 0.5. The Rust processor and load display have since changed. | Measure the same routing transitions on representative hardware. |

[ISSUE-002](#issue-002) covers duplicate playback heard **locally** while monitoring an app. [ISSUE-055](#issue-055) covers the **old 0.5 updater**. [ISSUE-060](#issue-060) records the outstanding ordinary-motion pause limitation and the maintainer’s design decision.

Use stable issue IDs when adding evidence. A version beside a fix identifies the release containing the change. Each entry records the extent of the check. The [earlier issue log](https://github.com/acoyeen/vine-mix/blob/v0.6.2/docs/KNOWN_ISSUES.md) retains the original reproductions, measurements and version-specific investigation notes.

## Open investigations and operating limits

<a id="issue-066"></a>

### ISSUE-066 · A Limiter that is bypassed while reducing resumes from that reduction when it is switched back on

**Found by code review · 7 December 2026. Confirmed by reading; kept as it is because it matches 0.5. Not measured by ear.** While a Limiter, or a Compressor in Limit mode, is bypassed its gain is not updated (`crates/vinemix-dsp/src/processor.rs`, the limiter stage of `process_node`). Bypass fades the held reduction out with the 10 ms wet ramp. Switching the node back on applies the held reduction at once and lets it recover at the Release time. If the limiter was reducing when it was bypassed and the programme is quieter when it returns, the level drops by up to the old reduction for one Release time. A programme that is still as loud needs that reduction anyway.

The expected result is that a limiter switched back on starts from no reduction unless the programme calls for it.

The 0.5 engine does the same, line for line (`crates/vinemix-oracle/reference/src/graph.cpp`), and the Rust processor is held to the same samples as that engine. The parity comparison now includes a Limiter bypass round trip (`crates/vinemix-oracle/tests/graph_parity.rs`, `live_edits_match_reference`) and it matches.

**Maintainer's decision needed.** Releasing the held gain once the bypass fade has finished would remove the dip and would take the Limiter out of the bit-exact comparison for that one transition. It has not been changed.

<a id="issue-065"></a>

### ISSUE-065 · Microsoft Defender quarantined the 0.6.0 desktop, and the desktop could rewrite its sign-in entry unasked

**Detection confirmed locally, 19 November 2026; sign-in correction in source, 7 December 2026, unreleased.** Defender recorded `Behavior:Win32/Persistence.A!ml` for the installed desktop. The record included the sign-in entry, Start menu shortcut and uninstall registration. Defender also blocked a read of a retained 0.6.0 desktop executable. The events do not identify the exact trigger or establish a false positive.

Code inspection found an independent sign-in defect. On launch the desktop could recreate a removed sign-in entry from a saved workspace preference, rewrite an existing entry, or retry a failed change every 30 seconds. It also opened the Run key with write access just to read it.

The expected result is that the sign-in entry changes only when the user changes **Start VineMix when I sign in**. The correction restricts registration changes to that Settings action, reads the entry with query access only, shows the entry for the current launcher when Settings opens, writes one absolute executable path and refuses an unknown one. A failed change shows an error and waits for a new user action. Unit tests use an injected setter and do not touch the real Run key.

This entry was first drafted on 19 November as ISSUE-057 on a development branch. That number now names a website issue, so it is recorded here under a new ID.

**Still open.** Keep Defender protection enabled. Vendor classification and verification of a corrected installation remain open; the correction has not been run in an installed build.

<a id="issue-064"></a>

### ISSUE-064 · Listeners heard the microphone twice, slightly apart, through the Virtual output

**Reported · 25 November 2026. Cause not established; not reproduced.** The maintainer reported that people in voice chat heard their microphone twice in a slightly delayed, layered way when it was sent by VineMix. The report did not give the date, whether a screen share was running or which devices were live at the time.

The expected result is one copy of the voice at the Virtual output.

**What was checked.** The maintainer's saved graph on 25 November has one serial microphone chain into the Virtual output and no microphone connection to any Listening output, so the screen-share capture described in [ISSUE-063](#issue-063) cannot carry the voice from this graph. The Virtual output ran in exclusive mode throughout the engine log. The Denoiser was fully wet, and its dry path is delayed to match (`crates/vinemix-dsp/src/effects/denoise.rs`), so it does not layer the voice once settled.

**Ruled out by the maintainer · 25 November 2026.** Two Microphone nodes feed the first node of that chain, a desk microphone and a headset microphone, and the engine log shows both devices running together for several hours on 24 November. The maintainer reports that the desk microphone's own hardware mute was on, so only one microphone carried the voice. Two live microphones were not the cause.

**Also checked in source, nothing found.** With one live microphone the saved graph gives the voice one route. Capture and playback correct clock drift by resampling and discard a stalled backlog; neither overlaps audio (`crates/vinemix-wasapi/src/worker.rs`). Bypass crossfades use the delay-matched dry signal (`crates/vinemix-dsp/src/processor.rs`). The headset devices dropped and returned three times during that session and each reopened as one stream in the log. This is a reading of the code, not a measurement.

**Still open.** Whether the graph differed at the time: a route around the Denoiser into the same Mix would arrive 30 ms ahead of the denoised voice. Whether listeners received the voice by a second route outside VineMix, such as an application's own voice chat using the headset microphone directly while VineMix sent the same microphone to another. Whether a screen share was running.

**Next step.** Capture the raw microphone and the Virtual output's recording endpoint together while speaking, and compare them in memory without saving audio: one arrival means the doubling is added after VineMix, two means it is in the send. Ask who heard it, in which application, and whether the graph was edited afterwards.

<a id="issue-063"></a>

### ISSUE-063 · Viewers of a screen share or screen recording hear audio twice while the person sharing hears it once

**Confirmed with a capture probe on Windows 11, 25 November 2026; optional correction in source, checked on one device with the same probe, unreleased; not checked with Discord or a recorder.** The maintainer passed on user reports: people watching a Discord screen share hear doubled audio, and the same is said of screen shares and screen recordings in general. The person sharing hears the audio once. The reports did not say which sound is doubled (an application, the microphone or both), whether the whole screen or one window was shared, or what the graphs looked like.

The expected result is that a viewer or a recording receives each sound once.

**Suspected cause.** A Listening output plays through Windows shared mode (`initialize_shared_stream` in `crates/vinemix-wasapi/src/stream.rs`; only a Virtual output takes the exclusive path, chosen in `crates/vinemix-engine/src/engine.rs` and `crates/vinemix-wasapi/src/worker.rs`). A shared-mode stream is ordinary application playback to Windows, so anything that captures system audio across playback devices also captures what VineMix plays. An application routed through VB-CABLE therefore reaches such a capture twice: its own playback to CABLE Input, which nobody hears locally, and the processed copy VineMix plays to the headphones later (about 169 ms when measured, below). The person sharing hears only the headphones. This is the same mechanism measured on 19 October 2026 for the virtual microphone send, when the mixer's shared-mode playback appeared in a process-loopback capture and its exclusive playback measured exactly zero ([microphone audio in Discord screen shares](APP_AUDIO.md#microphone-audio-in-discord-screen-shares)). That fix covered the Virtual output only, and the same section already notes that a physical output carrying the microphone is capturable.

Two other routes give the same symptom and are not yet told apart from the one above. A microphone monitored on a Listening output reaches viewers through voice chat and again through the stream audio. An application sent to the Virtual output reaches viewers through voice chat and again through the stream audio; that one is a routing consequence, not a leak, and sharing a single window does not remove it.

**Reproduction · 25 November 2026.** `crates/vinemix-wasapi/examples/share_capture_probe.rs` opens two Windows process-loopback captures and compares them in memory: all playback except the probe's own, on every device, and the engine's process tree alone. A second copy of the probe, started separately, played white noise at −40 dBFS into the virtual input's playback endpoint for 12 seconds; the installed 0.6.2 engine carried it through Virtual input, a Mix and Low / Mid / High to a shared-mode Listening output. Results from an 8-second capture:

| Observation | Result |
|---|---|
| Engine's process tree with nothing routed through the cable | Digital silence |
| Engine's process tree during the noise | −44.0 dBFS RMS: its Listening output is capturable |
| Engine's playback found in the all-playback capture | Median correlation 0.475 |
| The same noise found a second time in the all-playback capture | Median correlation 0.431, 168.7 ms before the engine's copy, in 29 of 29 quarter-second segments |
| Engine's playback against itself at that spacing (control) | 0.002 |

The all-playback capture therefore held the application's own stream and the engine's copy of it about 169 ms later, while only the engine's copy was audible. The spacing moved from 169.1 to 168.3 ms over the capture as the engine followed the device clocks, which is why a comparison over the whole take shows the second copy only weakly. No audio was written to disk. The noise was audible on the Listening output and did not reach the Virtual output.

**Not established.** That Discord's whole-screen audio captures this way is inferred from the October report and Discord's description of the option; Discord does not document its capture method, and no Discord session or recorder was run. The 169 ms is one measurement on one machine and includes the virtual cable's own buffering. No Windows setting was found that lets a playing application keep its own shared-mode stream out of other programs' captures: exclusion is chosen by the capturing program ([process loopback modes](https://learn.microsoft.com/windows/win32/api/audioclientactivationparams/ne-audioclientactivationparams-process_loopback_mode), read 25 November 2026).

**Workaround, untested.** Share the application window instead of the whole screen, so the share carries that application's own audio only. In a recorder, capture one source: the application or one playback device, not all system audio.

**Correction in source · 25 November 2026; unreleased.** A Listening output has a **Direct** button. With it on, the engine opens that device with exclusive WASAPI, as the Virtual output already does, so the output has no stream for another program to capture. It is off unless chosen, because nothing else can play to the device while VineMix holds it and Windows volume and effects for it do not apply. A direct output that cannot open stays stopped and gives its reason; it never falls back to shared playback. Output nodes on one device share one stream and switch together. The saved node gains an optional `direct` field, written only when true ([protocol](CONTROL_PROTOCOL.md#graph-configuration)). [Listening outputs in screen shares and recordings](APP_AUDIO.md#listening-outputs-in-screen-shares-and-recordings) describes the behaviour and its costs.

Exclusive playback on physical devices needed formats the virtual microphone path never offered: 24-bit samples, packed or in 32-bit containers. A read-only query (`crates/vinemix-wasapi/examples/exclusive_format_probe.rs`, which opens no stream) found a supported 48 kHz stereo format on each of the three active listening devices of the development machine: 24-bit packed, 32-bit, and 24-bit in 32-bit containers.

**Verification.** `scripts/verify-rust.ps1 -Offline` passed with every gate exercised on the uncommitted working tree: 385 tests in 30 suites, the lint gate, the C/C++ parity comparisons and the 0.5 serializer cross-check. The Direct button was looked at in the design preview (`--preview --preview-fixture`, no engine and no settings) in its on and off states. New tests cover the saved field, the whole-device rule in the engine and the interface, which nodes offer the control, padded 24-in-32 PCM encoding, the device rule for the direct transport and the direct failure messages.

**Device check · 25 November 2026.** `crates/vinemix-engine/examples/direct_output_probe.rs` ran a temporary second engine with its own settings and one path, Virtual input to a Listening output on one physical device, for 24 seconds in each mode. The same noise played into the virtual input's playback endpoint, and the capture probe was pointed at the temporary engine's process tree for 8 seconds:

| Direct | Output status | Temporary engine's process tree in the capture |
|---|---|---|
| Off | Running, shared mode, 0 underruns | −58.9 dBFS RMS: capturable |
| On | Running, "Direct output (exclusive WASAPI)" within 0.5 s, 48 kHz stereo, 0 underruns | −300.0 dBFS RMS (the probe's floor, digital silence): "the mixer process tree played nothing a capture can see" |

With Direct on, the installed engine's own shared-mode output on that device reported "Device busy; close its exclusive-mode application" within a second, and returned to Running by itself about a second after the temporary engine stopped. Its other paths logged no change. The all-playback capture also held unrelated sound in both runs, so the two-copies comparison from the reproduction was not repeated here; the measurement is the process tree's level alone.

**Not verified.** That sound left the device's speakers: the test level was about −60 dBFS and nobody listened for it, so the evidence for playback is the running status and the absence of underruns. One device and one format (of the three queried) were opened. The button was not used in the installed application, and the installed engine does not contain the change. Nothing was checked with Discord or a recorder.

**Next step.** Check Direct by ear and in a real Discord whole-screen share once a build with it is installed. Ask a reporter for their graph, the shared sound and whether the whole screen was shared, to tell this route from the other two.

<a id="issue-062"></a>

### ISSUE-062 · Setup updates can stop before installation when the Windows installer record is missing

**Locally repaired and verified on Windows 11, 21 November 2026.** The 0.6.0 Setup edition found the new releases and downloaded the 0.6.1 and 0.6.2 installers. Both matched the published checksums. The 0.6.2 installation had no new update journal. The required per-user uninstall record was missing. What removed it is unknown.

The expected result is that **Install and restart** can verify the installed copy, save the workspace and start Setup. On the affected installation, the previous completed update contained the exact registration for the installed version and folder. After checking the installed files and uninstaller against the release and local build records, restoring the missing registration made the 0.6.0 updater’s ownership check pass. The next check is the live installation when the user chooses to pause audio.

<a id="issue-007"></a>

### ISSUE-007: Automatic update checks can appear inactive and suppress failed retries

**0.6.2 behaviour reported · 26 November 2026**

The local development build now checks on opted-in foreground starts, downloads
verified releases when enabled and offers **Restart to update** beside the
layout lock. The development desktop passed its package check and reopened
against the existing engine. A published-version upgrade remains to qualify.

Turning on automatic updates appeared to do nothing in the reported session. The Rust setting enables discovery. A verified offer marks Settings, then the user chooses whether to download and install. An isolated development instance can promise a check even though its scheduler and installation path are disabled. The reporter’s launch mode, availability of a newer release and network result are unknown.

Check enablement against a known newer signed release in a packaged session, then compare the visible outcome in an isolated development session. IDEA-058 in the local ideas notebook records the selected automatic-download and user-controlled restart proposal. Beta 5 previously fixed scheduling and retry behaviour in the legacy desktop. [Rust scheduler](../crates/vinemix-ui/src/ui/updates.rs) · [Beta 5 release](releases/0.3.0-beta.5.md)

<a id="issue-044"></a>

### ISSUE-044: Reconnected input/output appears separately while the saved device remains Missing

**Partial fix in 0.6.0 · hardware trace open** · 2026-11-10

The chooser and audio worker now use the same identity rules. A proven replacement hides the stale Missing row. Ambiguous same-name endpoints stay separate so the user can reassign deliberately. The stale-row fix shipped in 0.6.0. Capture an anonymized physical off/on trace to check the remaining hardware case. [Device identity](../crates/vinemix-model/src/identity.rs) · [Device recovery](INPUT_AVAILABILITY.md)

<a id="issue-003"></a>

### ISSUE-003: Incomplete graph keyboard and accessibility workflows

**Partly addressed · accessibility checks open** · 2026-10-23

Pipeline traversal, arrow nudge/pan, F2 rename and focused-dial typing shipped in 0.5.0 Beta. The Rust controls also expose accessibility metadata and the Voice Color and EQ focus corrections shipped in 0.6.0. Full keyboard-only graph editing and screen-reader use still need an end-to-end check. Walk through selecting, connecting, renaming and inspecting a node with Narrator or NVDA. [Rust controls](../crates/vinemix-ui/src/ui/automation.rs) · [Repeated arrow keys](#issue-047)

<a id="issue-002"></a>

### ISSUE-002: Duplicate audio when monitoring an application

**Documented monitoring limitation** · 2026-10-20

Windows process-loopback capture copies an app’s audio while the original keeps playing. Monitoring the copy on the same headphones can double the sound for the mixer user. The supported workaround is to assign that app to VB-CABLE and monitor a single Virtual input. Automatic suppression of the original playback remains an open design question. [App routing](APP_AUDIO.md)

<a id="issue-005"></a>

### ISSUE-005: Dense-graph navigation and misleading Fit expectations

**Navigation shipped · pointer/DPI follow-up** · 2026-10-23

The 0.5.0 Beta release added 10–200% zoom, Quiet Blocks and an optional minimap. Home fits the graph and Frame selection focuses the selected nodes. Check pointer-only navigation at the smallest supported window and across display scales if the dense-graph complaint recurs. [Workspace controls](USER_GUIDE.md) · [Minimap update in 0.6.1](releases/0.6.1.md)

<a id="issue-027"></a>

### ISSUE-027: Maximum Distortion graph has insufficient routing-fade timing margin

**Historical capacity finding · Rust retest open** · 2026-11-06

A 30-Distortion routing fade exceeded the 5 ms budget on one host in 0.5, even after optimization. The 0.6 Rust effect was redesigned and measured faster in isolation. The original whole-graph transition result cannot be transferred to it. Repeat the same workload with the Rust effect and record the host, median and p99. [Release measurements](RELEASE_0.5.0_QUALIFICATION.md) · [Rust Distortion](../crates/vinemix-dsp/src/effects/distortion.rs)

<a id="issue-030"></a>

### ISSUE-030: Many RNNoise nodes exceed the real-time processing budget

**Historical capacity finding · Rust ceiling unqualified** · 2026-11-06

In the 0.5 synthetic test, 30 RNNoise nodes took 11.59 ms median and 15.12 ms p99 during routing fades on one host. No live dropout was established. The 32-node limit bounds graph structure and is no guarantee of processing capacity. Reuse one denoised source before branching where possible. Measure representative Rust graphs before proposing a hard limit. The Rust engine already measures processing load. [0.5 measurements](RELEASE_0.5.0_QUALIFICATION.md) · [Rust load telemetry](../crates/vinemix-engine/src/processing_load.rs)

<a id="issue-055"></a>

### ISSUE-055: A 0.5 update can cancel before installing 0.6

**Legacy upgrade limitation · workaround available** · 2026-11-18

The released 0.5 client can cancel after download and before replacement. Successful updates were also observed. On a failed attempt, quit after saving and use the matching manual package. A later client cannot change the worker already installed in 0.5. The intermittent shutdown acknowledgement remains a legacy limitation. [Upgrade instructions](INSTALLATION_AND_UPDATES.md#upgrading-from-05-to-06) · [Qualification](../TESTING.md)

<a id="issue-060"></a>

### ISSUE-060 · Website visitors cannot pause the opening word sequence on the page

**Pause removed by design · limitation remains** · 2026-11-18

Keyboard play/pause passed a browser check on 19 November. The maintainer subsequently restored automatic playback and removed the visible control. Reduced motion selects a static wordmark. The ordinary-motion visitor still has no on-page pause. Revisit the design if that accessibility requirement is reopened. [Hero behaviour](https://github.com/acoyeen/vinemix-website/blob/main/src/hero-reader.js) · [Homepage](https://github.com/acoyeen/vinemix-website/blob/main/src/index.html)

## Fixes in the Rust releases

<a id="issue-061"></a>

### ISSUE-061 · The 0.6.0 standalone updater can stop before replacing its launcher

**Fixed in 0.6.2 and verified on Windows 11, 20 November 2026.** The released 0.6.0 standalone client discovered and downloaded the signed 0.6.1 update. After **Install and restart**, its worker reported “The standalone application could not be replaced” and requested manual repair. The original launcher kept its 0.6.0 hash. The workspace on disk matched the saved handoff checkpoint.

The expected result is a restart into the verified 0.6.1 launcher. The failure reproduced twice. After the second failure, replacing the launcher and choosing **Yes** to resume recovery started 0.6.1. The engine health check passed and the saved workspace and preferences matched. Follow the [standalone update instructions](INSTALLATION_AND_UPDATES.md#upgrading-from-060-to-061). The affected launcher inherited the Windows Read-only attribute from the test media. Windows returned access denied (5) while replacing a read-only file. Clearing that single attribute let the unmodified 0.6.0 client complete the signed update from inside VineMix. Version 0.6.2 handles this attribute in the original worker during future updates and records the Windows error on other failures. See [updating earlier standalone versions](INSTALLATION_AND_UPDATES.md#standalone-updates-from-060-or-061).

<a id="issue-054"></a>

### ISSUE-054: Audio load details show several percentages that read as a disagreement

**Fixed in 0.6.0** · 2026-11-12

The desktop shows one average load percentage and marks the busiest slice on the same bar. The presentation was checked in a design preview. Live-engine, display-scale and screen-reader feedback were outside that check. [Rust load presentation](../crates/vinemix-ui/src/processing_load.rs)

<a id="issue-053"></a>

### ISSUE-053: A middle-button drag that starts over a Rust dial turns the dial as well as panning

**Fixed in 0.6.0** · 2026-11-12

Only the primary button turns the dial. Middle-drag pans without changing the value or its history. The regression exercises three buttons at three zoom levels. [Dial tests](../crates/vinemix-ui/src/ui/dial_tests.rs)

<a id="issue-052"></a>

### ISSUE-052: Dragging a control writes the settings file about ten times a second

**Fixed in 0.6.0** · 2026-11-12

Dragging updates audio while deferring the settings write until release. The regression covers the desktop and engine. Killing the engine mid-drag can lose that uncommitted gesture. [Control protocol](CONTROL_PROTOCOL.md)

<a id="issue-051"></a>

### ISSUE-051: The redesigned Distortion starts far too loud on a quiet source

**Fixed in 0.6.0** · 2026-11-12

The quiet-source startup gain defect was caught in development. The corrected startup behaviour is in 0.6.0 and has synthetic quiet-source regressions. [Rust Distortion](../crates/vinemix-dsp/src/effects/distortion.rs)

<a id="issue-050"></a>

### ISSUE-050: Distortion's strength and loudness depend on the input level, and it delays the signal

**Redesign in 0.6.0 · listening comparison open** · 2026-11-11

The redesigned, level-aware Distortion and its extended 60 dB Drive range shipped in 0.6.0. The old oversampled design describes 0.5. Synthetic measurement covers level response and timing. A comparative listening session remains outstanding. [Rust Distortion](../crates/vinemix-dsp/src/effects/distortion.rs)

<a id="issue-049"></a>

### ISSUE-049: Voice Color grows quieter, not steadier, and sharper in sibilants as Character rises

**Redesign in 0.6.0 · listening comparison open** · 2026-11-11

The redesigned Voice Color and its later Character-range adjustments shipped in 0.6.0. Synthetic level and sibilance measurements are recorded. A comparative listening session remains outstanding. [Rust voice processor](../crates/vinemix-dsp/src/effects/voice.rs)

<a id="issue-048"></a>

### ISSUE-048: Rust crate notices state MIT terms for crates that publish no licence file

**Review completed for 0.6.0** · 2026-11-10

The generator requires a supplement when a crate ships no licence text. On 18 November all 14 supplements were checked against upstream sources and published metadata. The AccessKit entries include the Chromium notice. Release builds reject pending supplements. This closes the outstanding review recorded on 10 November. [Review record](../licenses/rust-supplements/README.md) · [Generator](../tools/rust-notices.py)

<a id="issue-047"></a>

### ISSUE-047: Arrow keys leave the Rust Voice Color pad and EQ plot after one step

**Fixed in 0.6.0** · 2026-11-10

The Voice Color pad and EQ plot retain focus through repeated arrow-key edits. Automated keyboard interactions cover both controls. Broader assistive-technology checks remain under [ISSUE-003](#issue-003).

<a id="issue-046"></a>

### ISSUE-046: Escape in Rust Settings search closes the menu instead of clearing the search

**Fixed in 0.6.0** · 2026-11-10

Escape clears a nonempty Settings query and leaves the menu open. Escape with an empty query closes the menu. [Settings tests](../crates/vinemix-ui/src/ui/app_tests.rs)

<a id="issue-045"></a>

### ISSUE-045: Typing on a focused Rust dial doubles the first digit

**Fixed in 0.6.0** · 2026-11-10

The dial consumes the first text event once, so the entry starts with one digit and subsequent digits append. [Dial interaction tests](../crates/vinemix-ui/src/ui/dial_tests.rs)

<a id="issue-043"></a>

### ISSUE-043: Settings search insertion caret is misaligned in Rust

**Alignment corrected in 0.6.0 · native appearance unconfirmed** · 2026-11-10

Centring the Rust search field removed a measured 2.5-point offset. The caret, placeholder and typed-text regression covers four scales. The native blinking caret still needs visual confirmation if the reported offset persists. [Desktop tests](../crates/vinemix-ui/src/ui/app_tests.rs)

<a id="issue-042"></a>

### ISSUE-042: Clearing Settings search leaves a roughly two-row scrollable menu

**Fixed in 0.6.0** · 2026-11-10

Settings recomputes its maximum height from available window space each frame. Regression tests cover clearing a query, repeated searches and small windows at different scales. [Desktop tests](../crates/vinemix-ui/src/ui/app_tests.rs)

<a id="issue-041"></a>

### ISSUE-041: Cable tooltip is anchored to the canvas rather than the hovered cable

**Fixed in 0.6.0** · 2026-11-10

The tooltip attaches to the hovered point and has a per-cable identity. A canvas regression covers four window, scale and zoom combinations. The original installed placement was never independently reproduced. [Rust canvas](../crates/vinemix-ui/src/ui/canvas/)

<a id="issue-040"></a>

### ISSUE-040: Backwards text selection collapses on first focus in a Rust dial entry

**Fixed in 0.6.0** · 2026-11-10

Value entry preserves the pointer-down anchor during a drag. A click without a drag still selects the value. Tests cover forward and backward selections from focused and unfocused entries. [Dial tests](../crates/vinemix-ui/src/ui/dial_tests.rs)

<a id="issue-039"></a>

### ISSUE-039: Rust hover copy reintroduces previously separated instructions

**Fixed in 0.6.0** · 2026-11-10

The Rust tooltip audit moved operational instructions into Help and accessible descriptions. The recorded sweep checked 689 texts. Installed visual review and screen-reader use were outside that audit. [Tooltip coverage and limits](TOOLTIP_AUDIT_2026-11-10.md)

<a id="issue-038"></a>

### ISSUE-038: Rust practice EQ tooltip describes measured output audio

**Fixed in 0.6.0** · 2026-11-10

The practice EQ describes a calculated response, and its meters describe sample peaks. The live EQ keeps its measured-output description. [Practice help](../crates/vinemix-ui/src/ui/help.rs)

<a id="issue-037"></a>

### ISSUE-037: Rust advertises keyboard tooltip access without implementing it

**Fixed in 0.6.0** · 2026-11-10

Keyboard focus reveals help after a delay or immediately with Ctrl+Shift+F10. Escape or pointer input dismisses it. Widget tests cover focus transfer. Screen-reader interaction remains part of [ISSUE-003](#issue-003).

<a id="issue-036"></a>

### ISSUE-036: Open Rust node dropdown retains its larger width after zooming out

**Fixed in 0.6.0** · 2026-11-10

An open device list recomputes its width each frame and can shrink on zoom-out. The zoom regression covers both directions. [Widget tests](../crates/vinemix-ui/src/ui/widgets_tests.rs)

<a id="issue-035"></a>

### ISSUE-035: Returning assigned Rust output reportedly flashes Unassigned

**Fixed in 0.6.0** · 2026-11-10

An assigned output reports Resolving until its worker returns a real status. The regression reproduces the prior status sequence. A physical endpoint return was outside that check. [WASAPI worker](../crates/vinemix-wasapi/src/worker.rs)

<a id="issue-034"></a>

### ISSUE-034: Rust update checks/downloads block Quit and cancel slowly

**0.6.0 fix · additional personal-branch changes** · 2026-11-10

Quit can cancel a check or download. Installation handoff remains protected. The original fix and stalled-server tests are in 0.6.0. The personal branch also revises HTTP cancellation after the 0.6.2 tag. The original review did not exercise a live tray quit against the update service. [Transport](../crates/vinemix-update/src/http.rs) · [Update tests](../crates/vinemix-ui/src/update/tests.rs)

<a id="issue-033"></a>

### ISSUE-033: Rust damaged interface preferences are overwritten without preservation

**Fixed in 0.6.0** · 2026-11-10

The desktop preserves an unreadable preferences file before replacement and can recover groups from the last-good backup. Regression fixtures use disposable files. [Preferences](../crates/vinemix-ui/src/preferences.rs)

<a id="issue-032"></a>

### ISSUE-032: Rust live app/device selector retains an invalid highlighted index

**Fixed in 0.6.0** · 2026-11-10

A changing inventory no longer leaves an invalid highlighted array index. The chooser follows row identity and handles shrinking, empty, reordered and disabled rows. [Widget tests](../crates/vinemix-ui/src/ui/widgets_tests.rs)

<a id="issue-031"></a>

### ISSUE-031: Rust effect configuration/adoption allocates on the mixer path

**Fixed in 0.6.0** · 2026-11-10

Effect configuration, state adoption and reset use copyable settings. The device-free allocation regression counts allocations on the calling thread across effect kinds. Live mixer-loop allocation was outside that test. [Allocation regression](../crates/vinemix-dsp/tests/realtime_alloc.rs)

## Website fixes and retired designs

<a id="issue-056"></a>

### ISSUE-056 · Website release discovery can replace the saved download with an older version

**Published website** · 2026-11-18

A verified or saved stable version forms the download floor. Older feeds cannot silently downgrade it. Website checks cover older, equal, newer, incomplete and prerelease candidates. [Release selection](https://github.com/acoyeen/vinemix-website/blob/main/src/releases.js)

<a id="issue-057"></a>

### ISSUE-057 · Website driver download names differ from their visible labels

**Published website** · 2026-11-18

Both driver ZIP links now start with their visible labels. The published page passed the label-in-name check. OS speech input was outside that check. [Download panel](https://github.com/acoyeen/vinemix-website/blob/main/src/index.html)

<a id="issue-058"></a>

### ISSUE-058 · Website share description still calls the stable release a beta

**Published website** · 2026-11-18

The published sharing metadata uses evergreen copy and a 1200 × 630 image. Third-party preview cache refresh is external to the site. [Homepage metadata](https://github.com/acoyeen/vinemix-website/blob/main/src/index.html)

<a id="issue-059"></a>

### ISSUE-059 · Missing website pages offer no way back

**Published website** · 2026-11-18

A missing nested page returned the recovery page and HTTP 404 on the canonical site and a redirect alias. [404 page](https://github.com/acoyeen/vinemix-website/blob/main/src/404.html)

<a id="issue-021"></a>

### ISSUE-021: Refresh flashes the expanded logo and resizes the scrollbar

**Published website** · 2026-10-27

The October deployment corrected the expanded-logo flash, shader startup and initial scrollbar/page movement. Subsequent homepage changes are recorded in the [website publication history](https://github.com/acoyeen/vinemix-website/blob/main/HOSTING.md).

<a id="issue-020"></a>

### ISSUE-020: Website Download and keyboard skip miss destination focus

**Published website** · 2026-10-27

The hero Download link and keyboard skip use the shared section-navigation handler to move focus. Their fragment targets also work without JavaScript. [Navigation checks](https://github.com/acoyeen/vinemix-website/blob/main/scripts/check-page-navigation.mjs)

<a id="issue-019"></a>

### ISSUE-019: Pipeline loading can outlive a disconnected component

**Published website** · 2026-10-27

The pipeline discards stale asynchronous results after disconnection or reconnection and waits for a usable layout before sizing. [Pipeline lifecycle checks](https://github.com/acoyeen/vinemix-website/blob/main/scripts/check-pipeline.mjs)

<a id="issue-018"></a>

### ISSUE-018: Website release refresh stalls after reconnecting

**Published website** · 2026-10-27

Release discovery retries after reconnection and handles an in-flight failure without looping. The original reconnect cases were covered by the website regression checks. [Release checks](https://github.com/acoyeen/vinemix-website/blob/main/scripts/check-releases.mjs)

<a id="issue-017"></a>

### ISSUE-017: Header logo jitters when expanding

**Published website** · 2026-10-27

The compact symbol stays docked until expansion begins. The recorded browser check covered the trigger gap and completion after scrolling stopped. [Header behaviour](https://github.com/acoyeen/vinemix-website/blob/main/src/header.js)

<a id="issue-016"></a>

### ISSUE-016: Open-source button GitHub icon does not invert on hover

**Published website** · 2026-10-27

The GitHub icon’s dark backing was removed and the icon follows the label’s inversion on hover and focus. The interaction passed the recorded local browser check. [Website styles](https://github.com/acoyeen/vinemix-website/blob/main/src/styles.css)

<a id="issue-015"></a>

### ISSUE-015: Scroll for more remains visible after scrolling

**Published website** · 2026-10-27

The scroll cue fades as the visitor moves down the page. The recorded browser checks covered intermediate opacity, focus removal and restoration when scrolling back. [Scroll story](https://github.com/acoyeen/vinemix-website/blob/main/src/scroll-story.js)

<a id="issue-014"></a>

### ISSUE-014: Landing action contents and metadata drift from the selected design

**Published website** · 2026-10-26

The selected design now has one Download action on the hero and a boxed Docs link in the header. The earlier two-button mockup is retired. [Homepage](https://github.com/acoyeen/vinemix-website/blob/main/src/index.html)

<a id="issue-013"></a>

### ISSUE-013: Low / Mid / High and Ducking website meters do not animate

**Published website** · 2026-10-25

The story’s tone and Ducking cards now draw animated meter overlays. The page uses a visual simulation. [Story meters](https://github.com/acoyeen/vinemix-website/blob/main/src/story-meters.js)

<a id="issue-012"></a>

### ISSUE-012: Scroll-story main heading is partly clipped

**Published website** · 2026-10-25

The scroll-story heading now takes its natural height. Historical viewport checks covered the revised layout. The original clipping was reported at a particular viewport and its cause was never reproduced there. [Story stylesheet](https://github.com/acoyeen/vinemix-website/blob/main/src/story.css)

<a id="issue-010"></a>

### ISSUE-010: Word-reader prototype logo jitters at collapse finish

**Retired prototype** · 2026-10-24

The 24 October correction synchronized the last movement of the lettering and symbol in the standalone word-reader prototype. Browser samples covered its endpoints. The prototype was retired and visual sign-off on that prototype was never recorded.

## Earlier desktop releases and reclassified reports

<a id="issue-029"></a>

### ISSUE-029: Malformed channel/process numbers silently narrow to other identities

**Fixed in 0.5.0 Beta** · 2026-11-06

0.5.0 Beta rejects malformed channel and process identifiers before narrowing their values. Invalid settings are retained for recovery. [0.5.0 qualification](RELEASE_0.5.0_QUALIFICATION.md) · [Rust model](../crates/vinemix-model/src/)

<a id="issue-028"></a>

### ISSUE-028: Short cables fold back instead of flowing directly between sockets

**Fixed in 0.5.0 Beta** · 2026-11-06

Distance-scaled cable control points corrected foldback on short connections in 0.5.0 Beta. Detached geometry and rendering checks covered the change. [Release record](../CHANGELOG.md)

<a id="issue-026"></a>

### ISSUE-026: Echo Time changes replay stored repeat mixtures

**Fixed in 0.5.0 Beta** · 2026-11-05

Changing Echo Time clears the previous repeat pattern through a short fade. The revised finite repeats and echo-only output shipped in 0.5.0 Beta. The maintainer’s listening feedback is recorded in the original issue history. [Echo release](releases/0.5.0-beta.md)

<a id="issue-025"></a>

### ISSUE-025: Settings menu clips lower options despite available space

**Fixed in 0.5.0 Beta** · 2026-11-04

0.5.0 Beta removed the fixed cap that hid lower Settings options. A later Rust defect after clearing a search has its own regression in [ISSUE-042](#issue-042).

<a id="issue-024"></a>

### ISSUE-024: Undo history resets after a virtual-input Level adjustment

**Fixed in 0.5.0 Beta** · 2026-11-04

The 0.5.0 Beta serializer and history correction preserved decimal Level acknowledgements. The maintainer reported a successful manual Undo check. The original live incident was never replayed. [0.5.0 qualification](RELEASE_0.5.0_QUALIFICATION.md) · [Current Rust edit history](../crates/vinemix-ui/src/history.rs)

<a id="issue-023"></a>

### ISSUE-023: Update rolls back after a successful package check

**Corrected 0.4.0 Beta** · 2026-10-28

The corrected 0.4.0 Beta packages addressed rollback after the package check. An already-installed affected worker needs the corrected Setup manually because the release number was reused. [0.4.0 qualification](RELEASE_0.4.0_QUALIFICATION.md)

<a id="issue-022"></a>

### ISSUE-022: Selected nodes fall behind overlapping nodes

**Fixed in 0.4.0 Beta** · 2026-10-28

The most recently selected or dragged node stays in front. Moving a group preserves its members’ relative order. Released in 0.4.0 Beta. [Changelog](../CHANGELOG.md)

<a id="issue-011"></a>

### ISSUE-011: Local UI activation helper rejects a newly opened controller

**0.5.0 tooling hardening · original cause unknown** · 2026-11-04

The local activation helper’s controller identity check was hardened during 0.5.0 qualification. Guarded launch and isolated identity fixtures passed at the time. The cause of the original startup failure remains unknown. [0.5.0 qualification](RELEASE_0.5.0_QUALIFICATION.md)

<a id="issue-009"></a>

### ISSUE-009: Update window does not match the minimal application interface

**Reclassified** · 2026-10-24

Reclassified as TWEAK-004. The update window shipped in Beta 5. The consistent information windows followed in 0.4.0 Beta. [Release history](../CHANGELOG.md)

<a id="issue-008"></a>

### ISSUE-008: Installed Beta 2 reopens after an attempted Beta 4 update

**Metadata fixed in Beta 5 · original incident unconfirmed** · 2026-10-24

The Beta 4 engine’s version text could cause an older worker to reject a valid package and restore the previous installation. Beta 5 corrected the metadata and added package checks. The tester’s original incident was never independently reproduced. [Beta 5 release](releases/0.3.0-beta.5.md)

<a id="issue-006"></a>

### ISSUE-006: Website node route is hard to follow

**Reclassified** · 2026-10-24

Reclassified as TWEAK-009. It covers website route layout and copy. The implemented walkthrough is in the [homepage source](https://github.com/acoyeen/vinemix-website/blob/main/src/index.html).

<a id="issue-004"></a>

### ISSUE-004: Precise value edits can be discarded on focus loss

**Fixed in 0.4.0 Beta** · 2026-10-23

Leaving a valid numeric field commits the edit. Invalid text remains available to correct or cancel. Apply and Cancel are available from the value menu. The focus-loss fix shipped in 0.4.0 Beta. [Rust dial implementation](../crates/vinemix-ui/src/ui/dial.rs)

<a id="issue-001"></a>

### ISSUE-001: Settings search caret overlaps the placeholder word

**Fixed in 0.4.0 Beta** · 2026-10-24

The placeholder and typed text were aligned with the insertion point in the 0.4.0 Beta desktop. The Rust caret had a separate layout defect, tracked in [ISSUE-043](#issue-043).
