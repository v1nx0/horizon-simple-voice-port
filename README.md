<div align="center">

<img src="icon.png" alt="Mod icon: a microphone with blue sound waves" width="128">

# Simple Voice Chat for Horizon

**Proximity voice chat for Horizon (Minecraft 26.3 and 26.4.1 in Rust), written from scratch in Rust and compatible with Simple Voice Chat 2.4 to 2.7.**

<img src="docs/banner.png" alt="Voice chat status icons: talking, whispering, speaker, group, muted, off, forced muted, disconnected" width="600">

![Protocol](https://img.shields.io/badge/SVC%20protocol-21-5865f2)
![Server](https://img.shields.io/badge/server-Linux%20%7C%20Windows-2ea44f)
![Client](https://img.shields.io/badge/client-Windows-0078d4)
![Language](https://img.shields.io/badge/made%20with-Rust-b7410e)

[**Download the latest release**](https://github.com/v1nx0/horizon-simple-voice-port/releases/latest)

</div>

---

## Contents

- [What it is](#what-it-is)
- [Install](#install)
- [Features](#features)
- [Icons and textures](#icons-and-textures)
- [Older clients](#older-clients)
- [Older servers](#older-servers)
- [Not included](#not-included)
- [Building](#building)
- [Tests](#tests)
- [Developer notes](#developer-notes)
- [Licensing and wording](#licensing-and-wording)

## What it is

A Rust port of [Simple Voice Chat](https://github.com/henkelmax/simple-voice-chat) 2.7.0 (compatibility version 21) as two native Horizon mods:

| Mod | Side | What it does |
| --- | --- | --- |
| `voicechat.hmod` | server | The voice server, on a dedicated server or inside your own game for singleplayer and LAN worlds. Players join with the normal Simple Voice Chat client mod (2.7.x, or 2.5.x / 2.6.x with `backwards_compatibility`) or with the client mod below, and the Horizon server relays their voice. |
| `voicechat_client.hmod` | client | The voice client for Horizon players. Works with this server mod and with Java servers running Simple Voice Chat 2.4 to 2.7. |

`e2e/` is a test-only crate that runs the client against the server code over real UDP.

## Install

**Works on** these Horizon versions, Stable and Nightly, with the same two files:

| Horizon version | Minecraft |
|---|---|
| Nightly *Dec 25* (`0342a42`) | 26.4.1 |
| Stable *Week of Dec 21* and Nightly *Dec 24* (`ee172b7`) | 26.4.1 |
| Nightly *Dec 20* (`c666da0`) | 26.3 |

Newer versions should work too, as long as Horizon doesn't change something the mod uses. On versions before Dec 20 the launcher leaves the mod out of the build: pick a newer one in the instance's settings (Installation, Game version), then build again.

**Players:** add `voicechat_client.hmod` to your Horizon instance. The first time you join a server with voice chat, press **V** to run the setup.

**Voice in your own worlds (singleplayer and LAN):** the player who opens the world needs **both** mods: `voicechat_client.hmod` and `voicechat.hmod`. Horizon keeps client and server code in separate mods, so the client mod alone can't run the voice server, even after you open to LAN. Press **Build** in the launcher after adding the server mod.

| Player | Needs |
|---|---|
| Opens the LAN world (host), or plays singleplayer | `voicechat_client.hmod` **and** `voicechat.hmod` |
| Joins the LAN world | `voicechat_client.hmod` only (or the Java Simple Voice Chat mod) |

Without the server mod the voice chat screen says *No speaker available* (the Java mod's wording when it isn't connected). To turn voice off in your own worlds, set `run_local_server=false` in `config/voicechat/voicechat-client.properties`.

> [!NOTE]
> In a LAN world the voice server listens on a random UDP port. Windows asks once per game build whether the game may use the network: allow it, or friends join but have no voice.
>
> Horizon's **Play with Friends** invite codes tunnel only the game connection, so friends who join that way get no voice (like e4mc in the Java mod). Plain LAN, or a VPN such as Tailscale or ZeroTier, carries voice.

**Server owners:** build the server mod into a dedicated-server engine (see [Building the server](#building-the-server)) and open **UDP port 24454** (`port` in `config/voicechat/voicechat-server.properties`) on the firewall. The client mod is optional: players without it can still join the server.

## Features

### Server (ported from SVC)

- **Plugin channels:** all 14 `voicechat:*` channels, byte for byte.
- **UDP voice protocol:** AES-128-GCM, the HMAC address check, keep-alives, rate limits, and the external ping.
- **Proximity and whisper:** distances, broadcast range, and spectator interaction and possession.
- **Groups:** normal, open and isolated groups, with passwords.
- **Player states:** muted, disabled and disconnected, plus forced mute and deafen from permissions.
- **Commands:** `/voicechat [help|test|invite|join|leave]`, with group-name completion.
- **Permission nodes:** `voicechat.listen`, `voicechat.speak` and `voicechat.groups` (everyone by default), and `voicechat.admin` (permission level 2).
- **Config files:** `config/voicechat/voicechat-server.properties` and `translations.properties`, with the same keys, defaults and comments as SVC.

### Client

- **Connection** (SVC's `ClientVoicechatConnection`): asks for the secret when you join (and again after a proxy moves you to another server), reads the voice host as SVC does (empty, a bare port, or `host:port`), then authenticates over UDP, passes the connection check, echoes keep-alives and pings, and reconnects after ten missed keep-alives.
- **Screens:** SVC's layout on Horizon's mod screen, drawn with our own art.
  - **Menu (V):** mute, disable and hide-icons toggles, and buttons for Settings, Groups and volumes.
  - **Settings:** volume, mic boost, mic test with a level meter, push to talk or voice, rebinding push to talk, the voice level threshold, positional sound, noise filter, speech detection, and the microphone and speaker pickers. The speaker picker has a test-sound button on the chosen speaker.
  - **Groups:** the list to join (with a password screen for locked groups), create a group (name, optional password, normal/open/isolated), and your group's members (you included) with mute, disable, show-group-HUD and leave buttons. The group HUD lists your group's members at the top left.
  - **Volumes:** a Players tab with a search box and a 0-400% slider per player (with a live level bar), and an Other tab for sounds that aren't a player's voice. Hovering a group member shows the same slider. Saved in SVC's `player-volumes.properties` and `category-volumes.properties`.
  - Player heads are the real skin faces with the hat layer.
- **Microphone:** cpal 0.16 captures the default or configured device, downmixes and resamples to 48 kHz mono, and cuts 20 ms frames. RNNoise (the pure-Rust `nnnoiseless` port) gives each frame a speech probability and, with `denoiser` on, removes background noise. Push to talk or voice activation: automatic (speech probability 0.5 and up, `voice_activity_detection`) or by peak dB against `voice_activation_threshold`, with SVC's deactivation delays, whisper, and the empty stop packet when you stop talking.
- **Opus:** `rusty-opus` 1.2.1, pure Rust and bit-exact with libopus both ways (tested), with the server's codec (VOIP, AUDIO or RESTRICTED_LOWDELAY) and MTU.
- **Playback:** one decoder per speaker. Packets that arrive out of order wait for the missing one, up to `audio_packet_threshold`, before it is given up and concealed (up to three frames). Each voice gathers `output_buffer_size` frames before it starts. Proximity voice fades with OpenAL's linear distance model and pans by where the speaker stands relative to your view; group voice plays unpanned.
- **Devices:** SVC's DeviceTracker. Once a second the audio thread reopens a device that disappeared, or follows the system default or the chosen device when it changes or comes back.
- **Keys** (Options > Controls > Voice chat): push to talk and whisper (unbound, as in SVC), mute microphone (M), turn voice chat off or on (N). Mute and off are saved and sent to the server.
- **HUD and head icons:** see [Icons and textures](#icons-and-textures).
- **Singleplayer and LAN:** with the server mod installed in the same instance, the voice server runs inside your game, as SVC's does: on a free UDP port, listening on every address, unless `run_local_server` is off.
- **Gain:** SVC's Gain: Auto / Manual button beside the microphone slider (settings and the voice activation setup). Auto is automatic gain control.
- **Recording:** the record button on the main screen (when the server allows recording) and the Toggle Recording key write one 320 kbps stereo MP3 per player to `voicechat_recordings/<time>/` (or `recording_destination`), lined up on one timeline. `recording_quality` works as in SVC (LAME's `-q`: 0-2 full noise shaping, higher numbers less, 7-9 none) through a vendored copy of the pure-Rust `rusty_mp3` encoder (Apache-2.0, `client/src/mp3/`) with that setting added. Settings > Recordings folder picks the folder (type or paste a path; Default goes back to `voicechat_recordings`; Open folder shows it). Folders are named in UTC time, with the running time and disk estimate between the buttons. Click the saved folder in chat to open it.
- **Debug overlay:** Alt + the menu key (V) shows SVC's debug overlay.
- **Quick player volume** (ours, not in SVC): hold Left Alt while looking at a player, then scroll to change their volume in 10% steps, 0 to 400%; it stays on that player until you let go. A grey Minecraft-style panel over the hotbar shows their head, name and volume on a bar notched at each 100%. Settings > Volume key picks the key (a keyboard key or a mouse button; Escape turns it off). Saved like the Volumes screen's sliders.
- **Old icons** (ours, not in SVC): Settings > Icons switches between the new icons and the ones from v0.4.3 and before (`old_icons` in the config).
- **First-run setup:** SVC's onboarding screens (introduction, skip, speaker, microphone, push to talk or voice activation, finish), shown by any voice chat key until done, with SVC's chat hint on joining. Ctrl+Alt+V starts it again.
- **Config:** `config/voicechat/voicechat-client.properties`, with all of SVC's keys and defaults (including `mute_on_join`, `show_nametag_icons`, `show_hud_icons`, `show_fake_players_disconnected`). Comments are ours.
- **Light on the CPU:** RNNoise costs about 81 µs per 20 ms frame and runs only for frames that can be heard. The device check takes about 6 ms once a second, on the audio thread.

## Icons and textures

All art is our own, in `client/assets/voicechat_client/textures/`. The previews below are enlarged and shown on a dark background; the game draws them at their real size. The icons from v0.4.3 and before are in an `old/` folder beside the new ones.

### Old and new icons

Version 0.5.0 redrew every icon in one style: a dark outline so it shows on any background, light from the top left, and no checkerboard shading. In each pair the old icon is on the left and the new one on the right, with the real size below. Prefer the old look? Switch back in **Settings > Icons**.

<img src="docs/icons/old_and_new.png" alt="Every icon before (left) and after (right) the redraw" width="900">

### HUD icons

Your own voice status, at the bottom left of the screen (`hud_icon_pos_x` / `hud_icon_pos_y`, scaled by `hud_icon_scale`). Shown in SVC's order: the first that applies wins. "Forced" icons carry a gold padlock: the server set that state through permissions.

| Icon | File | Shown when |
| :---: | --- | --- |
| <img src="docs/icons/hud/disconnected.png" width="40"> | `hud/disconnected` | Not connected to the voice server (after a 5 s start-up) |
| <img src="docs/icons/hud/speaker_forced_off.png" width="40"> | `hud/speaker_forced_off` | The server turned your voice chat off |
| <img src="docs/icons/hud/speaker_off.png" width="40"> | `hud/speaker_off` | You turned voice chat off (N) |
| <img src="docs/icons/hud/microphone_forced_off.png" width="40"> | `hud/microphone_forced_off` | The server muted your microphone |
| <img src="docs/icons/hud/microphone_off.png" width="40"> | `hud/microphone_off` | You muted your microphone (M) |
| <img src="docs/icons/hud/whisper.png" width="40"> | `hud/whisper` | You are whispering |
| <img src="docs/icons/hud/microphone.png" width="40"> | `hud/microphone` | You are talking |

### Head icons

Drawn next to other players' name tags, facing the camera, in SVC's order. They also show beside the floating names some servers hang on players (Donut SMP), and move out to clear a rank in the name.

| Icon | File | Shown when the player is |
| :---: | --- | --- |
| <img src="docs/icons/nametag/whisper_speaker.png" width="40"> | `entity/nametag/whisper_speaker` | Whispering |
| <img src="docs/icons/nametag/speaker.png" width="40"> | `entity/nametag/speaker` | Talking |
| <img src="docs/icons/nametag/disconnected.png" width="40"> | `entity/nametag/disconnected` | Not connected to voice chat |
| <img src="docs/icons/nametag/group.png" width="40"> | `entity/nametag/group` | In a different group from you |
| <img src="docs/icons/nametag/speaker_forced_off.png" width="40"> | `entity/nametag/speaker_forced_off` | Voice chat turned off by the server |
| <img src="docs/icons/nametag/speaker_off.png" width="40"> | `entity/nametag/speaker_off` | Voice chat turned off |
| <img src="docs/icons/nametag/microphone_forced_off.png" width="40"> | `entity/nametag/microphone_forced_off` | Muted by the server |
| <img src="docs/icons/nametag/microphone_off.png" width="40"> | `entity/nametag/microphone_off` | Muted |

### Button icons

Toggle buttons use a 2x2 sheet: top left off, top right on, bottom left greyed out.

| Icon | File | Used for |
| :---: | --- | --- |
| <img src="docs/icons/buttons/microphone_button.png" width="72"> | `icons/microphone_button` | Mute button in the menu and group screen, and the mic test button |
| <img src="docs/icons/buttons/speaker_button.png" width="72"> | `icons/speaker_button` | Turn voice chat off or on; also the speaker test-sound button |
| <img src="docs/icons/buttons/hide_button.png" width="72"> | `icons/hide_button` | Hide icons |
| <img src="docs/icons/buttons/record_button.png" width="72"> | `icons/record_button` | Record (off, recording, unavailable) |
| <img src="docs/icons/buttons/microphone.png" width="72"> | `icons/microphone` | Microphone rows in Select Microphone |
| <img src="docs/icons/buttons/speaker.png" width="72"> | `icons/speaker` | Speaker rows in Select Speaker |
| <img src="docs/icons/buttons/test_speaker.png" width="72"> | `icons/test_speaker` | Play the test sound on the chosen speaker |
| <img src="docs/icons/buttons/talk_outline.png" width="72"> | `icons/talk_outline` | Shape of the white frame round a talking member's head (group screen and group HUD); the mod draws it in whole pixels so it stays sharp |
| <img src="docs/icons/buttons/group_hud_button.png" width="72"> | `icons/group_hud_button` | Show the group HUD |
| <img src="docs/icons/buttons/adjust_volumes.png" width="40"> | `icons/adjust_volumes` | Opens the volumes screen |
| <img src="docs/icons/buttons/leave.png" width="40"> | `icons/leave` | Leave your group |
| <img src="docs/icons/buttons/back.png" width="40"> | `icons/back` | Back button on sub-screens |
| <img src="docs/icons/buttons/lock.png" width="40"> | `icons/lock` | Password-protected group in the group list |
| <img src="docs/icons/buttons/device_selected.png" width="40"> | `icons/device_selected` | The chosen microphone or speaker in the device pickers |
| <img src="docs/icons/buttons/search.png" width="40"> | `icons/search` | Search box on the volumes screen |
| <img src="docs/icons/buttons/other_volume.png" width="40"> | `icons/other_volume` | The "Other" sounds row on the volumes screen |
| <img src="docs/icons/buttons/category_arrow.png" width="40"> | `icons/category_arrow` | Category rows on the volumes screen |
| <img src="docs/icons/buttons/speaker_small_off.png" width="40"> | `icons/speaker_small_off` | Badge on a deafened player's head in the group HUD and lists |

### Screen panels

| Panel | File | Used for |
| :---: | --- | --- |
| <img src="docs/icons/panels/voice_chat.png" width="195"> | `gui/voice_chat` | The voice chat menu (195x76) |
| <img src="docs/icons/panels/voice_chat_settings.png" width="195"> | `gui/voice_chat_settings` | The settings screen (248x219) |
| <img src="docs/icons/panels/create_group.png" width="195"> | `gui/create_group` | Create a group |
| <img src="docs/icons/panels/enter_password.png" width="195"> | `gui/enter_password` | Enter a group's password |
| <img src="docs/icons/panels/list_panel.png" width="195"> | `gui/list_panel` | Group list, group members and device pickers (header, repeated row, footer) |
| <img src="docs/icons/panels/volumes_panel.png" width="195"> | `gui/volumes_panel` | The volumes screen |
| <img src="docs/icons/panels/voice_activation_slider.png" width="195"> | `gui/voice_activation_slider` | The mic level bar inside the voice activation slider |

## Older clients

With `backwards_compatibility=true` in `voicechat-server.properties` (off by default, as in SVC), clients on compatibility version 18 (SVC 2.5.x, AES-CBC) and 20 (SVC 2.6.x) can join too, with their packets translated as SVC does.

> [!WARNING]
> SVC calls this experimental and less secure: old clients send their player id instead of a connection id and skip the address check. Leave it off unless you need it.

## Older servers

The client joins Java servers running any Simple Voice Chat from 2.4 to 2.7:

| Server's SVC | Compatibility version | What differs |
|---|---|---|
| 2.7.x | 21 | Current format. |
| 2.6.x | 20 | No connection id (the player id stands in), no nonce in the voice handshake, older player state layout. |
| 2.5.x | 18 | As 2.6, plus AES-CBC voice packets, `voicechat:player_state(s)` channels, categories without translation keys. |
| 2.4.x | 17 | As 2.5, plus groups without the hidden flag and voice packets without a channel id (the sender stands in). |

The first request asks as 21. A server on another version answers "incompatible" and names its version; the client then asks again straight away in that version, and keeps it after proxy moves. Without a named version it tries 20. It never goes back to 21 after asking as 20: SVC makes one secret per stay, and its proxy plugin drops that secret if a newer request passes it first. Servers older than 2.4 (Minecraft 1.18.1 and before) are not supported.

## Not included

**Server:**

- **Java plugin API and its volume categories:** Horizon has no Java plugins, so the server never sends categories.
- **Proxy support** (Velocity/BungeeCord sniffing).
- **IPv6 clients:** the wildcard bind is IPv4 only.

**Client:**

- **Automatic gain control** is a port of SpeexDSP's AGC (BSD license, credited in `client/src/agc.rs`) with two changes: it uses RNNoise's speech probability instead of Speex's own, and it skips Speex's 20 ms delay.
- **Kept only so the file matches SVC's:** `java_microphone_implementation`, `use_natives`, `macos_check_microphone_permission`, `freecam_mode` (Horizon has no freecam mods).
- **Name tag details:** the head icon isn't drawn again see-through behind walls. The width of a rank is taken from the player list, so the icon can sit slightly off where a server's floating name differs.

## Building

You need Rust 1.99.1 (the SDK's version), `cargo-horizon-mod` and the Horizon Launcher. Install `cargo-horizon-mod` from a Horizon checkout with `cargo install --locked --path crates/cargo-horizon-mod`.

```sh
cargo test                      # protocol, crypto, config and a real-UDP client test
cargo horizon-mod build         # packs target/horizon-mod/voicechat.hmod
```

`package.ps1` builds and checks both `.hmod` files into `dist/`.

On Windows with MSVC Rust, `build` packs the `.hmod` but cannot compile it locally. The SDK ships Windows libraries only for `windows-gnu`.

### Building the server

**On Windows** (Horizon `ee172b7` or newer), run `horizon-launcher native-build --server-output <folder> --version nightly-2026-12-24-ee172b7 --trust-native-code <mod folder>`, where the mod folder holds only the server mod's own files (unpack `voicechat.hmod`). For `c666da0`, Horizon ships dedicated-server files only for Linux.

**On Linux or WSL** (done in WSL Ubuntu 26.04 with launcher 0.2.110; for 26.4.1 use `nightly-2026-12-24-ee172b7` and a Minecraft 26.4.1 install instead):

1. Install the Linux launcher (`horizon-launcher-linux-x86_64.tar.gz` from the `launcher@0.2.110` release). On a minimal Ubuntu it also needs `libxkbcommon-x11-0`.
2. Install the pinned nightly with `horizon-launcher install nightly-2026-12-20-c666da0`. Then prepare it from an existing Minecraft 26.3 install: `horizon-launcher prepare --version nightly-2026-12-20-c666da0 --minecraft /mnt/c/Users/<you>/AppData/Roaming/.minecraft`.
3. Copy the server mod's own files (`Cargo.toml`, `Cargo.lock`, `horizon-mod.toml`, `src/`) to a path without spaces. Leave out `client/`, `e2e/` and `target/`: they are not part of this mod. Files copied from a Windows drive arrive executable, so run `chmod 644` on them: the launcher refuses executable files in a mod.
4. Build with `horizon-launcher native-build --server-output ~/voicechat-server --version nightly-2026-12-20-c666da0 --trust-native-code .` It takes about 16 s and produces `horizon-engine` with `libmod_voicechat.so`.

Then point the server at the export (see `docs/modding/src/how-to/native-mods/12-standalone-server-export.md` in Horizon):

```sh
horizon-server --dir SERVER config set engine.path=/abs/OUT/horizon-engine
```

Smoke test: a throwaway offline server (`horizon-server init --eula ... --offline`, with `engine.path` set to the export) starts at 20 TPS. The log shows `[voicechat] Voice chat server started at port 24454`, the engine listens on UDP `0.0.0.0:24454`, `config/voicechat/` is written, and every `/voicechat` command registers.

### Building the client

The client builds on Windows (the SDK ships `windows-gnu` client files) into an instance:

```sh
cd client
horizon-launcher native-lock . --update-lock
horizon-launcher native-build --instance <instance> --version nightly-2026-12-20-c666da0 --trust-native-code .
```

`client/.horizon/sdk` must hold the pinned SDK (a copy of the server's works). Run `native-lock` only after the first `native-build` has fetched the mod tools. The launcher also refuses a lock whose graph differs from the game's: `num-traits` carries the `libm` feature in `Cargo.toml` for this, and `autocfg`, `toml_edit` and `indexmap` are pinned back to the game's versions with `cargo update --precise`.

Start the game with `play --instance <instance> --version <native build>`; without `--version` the launcher runs the plain nightly.

> [!TIP]
> WSL in NAT mode forwards `localhost` for TCP only, so join a WSL server by its own IP or the voice UDP never arrives.

## Tests

- `cargo test` in the root: protocol, crypto, config, legacy clients, and a real-UDP client test.
- `cargo test` in `client/`: protocol mirror, mixer, resampler, panning, levels, packet reordering, device tracking, the denoiser, onboarding and the head-icon placement.
- `cargo test` in `e2e/`: two client sessions connect to the real voice server over UDP, and an Opus-encoded tone from one reaches the other's mixer, panned to the correct side.

Tested in game (2026-12-18): two Horizon clients on a WSL test server, both connected to voice chat and hearing each other. On Donut SMP (2026-12-22): voice connects, and the talking icon shows beside a server-made name.

## Developer notes

<details>
<summary><b>How the Horizon-specific gaps were closed</b></summary>

- **Channel announcement.** When a player logs in, the mod sends `minecraft:register` with all 14 `voicechat:*` channels, as Paper and Fabric servers do. Horizon refuses `minecraft:` ids in `send_payload`, so this goes as a vanilla `minecraft:custom_payload` packet through `player_send_packet`, which refuses only `horizon:` channels.
- **Client channels.** SVC's channels are plain plugin channels, so the client registers none. It reads `voicechat:secret` in the `client_packet` hook, and sends `minecraft:register` and its requests as vanilla `custom_payload` packets through `send_packet`. This works on Paper, Fabric and Horizon servers alike. Declaring them as Horizon payloads instead makes the game refuse the mod at load.
- **Voice port and bind address.** These come from `server-port` and `server-ip` in `server.properties`. `horizon-server` rewrites that file from `server.toml` before every start, so it is exactly what the game binds. The mod reads it from the instance folder and falls back to the working directory.
- **Two mods.** The client is a separate mod because a `side = "server"` mod may not listen on client hooks, and a client-only mod never blocks a join (like SVC's client, it is optional).
- **Build pins.** `horizon-mod.toml` pins SDK `c666da0ce8` (2026-12-19) and mixins `e59da9094f` (the SDK names `4b21053b`, which launcher 0.2.110 refuses). The pin is the oldest supported build: the launcher carries the mod forward to newer ones when `cargo horizon-mod fits` passes. That check goes by names, so our own types avoid the game's (`Text`, `Reader`, `Button`, `Overlay`). `Cargo.lock` is pinned with `horizon-launcher native-lock`.
- **No native C libraries.** Crypto uses RustCrypto (`aes-gcm`, `hmac`, `sha2`, `getrandom`), not `ring`. The prebuilt game already links `ring`'s C code, and a mod may not add a second copy of a native library. Opus and RNNoise are pure Rust for the same reason.

</details>

<details>
<summary><b>Shared protocol files</b></summary>

`client/src/proto.rs`, `secret.rs` and `props.rs` are copies of the server's: the mod packager takes only a mod's own `src/`, and the launcher refuses dependencies outside the mod. A test fails if they drift; after changing one, run `cp src/proto.rs src/secret.rs src/props.rs client/src/`.

</details>

## Licensing and wording

Simple Voice Chat is "All Rights Reserved" (Max Henkel). This port copies none of its code, textures or text. The config comments, server messages and log lines are written in our own words. Only the translation keys, the config keys and defaults, and the network protocol stay identical, because real Simple Voice Chat clients depend on them. The client follows the same rule: the same layout and behavior, drawn with our own textures.
