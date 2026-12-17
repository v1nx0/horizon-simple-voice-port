# Simple Voice Chat for Horizon

A Rust port of [Simple Voice Chat](https://github.com/henkelmax/simple-voice-chat) 2.7.0 (compatibility version 21) as two native Horizon mods:

- **`voicechat`** (this folder, `side = "server"`): the voice server. Players join with the normal Simple Voice Chat client mod (2.7.x, or 2.5.x / 2.6.x with `backwards_compatibility`) or with the client mod below, and the Horizon server relays their voice.
- **`voicechat_client`** (`client/`, `side = "client"`): the voice client for Horizon players. See [Client mod](#client-mod).

`e2e/` is a test-only crate that runs the client against the server code over real UDP.

## Ported from SVC

- **Plugin channels:** all 14 `voicechat:*` channels, byte for byte.
- **UDP voice protocol:** AES-128-GCM, the HMAC address check, keep-alives, rate limits, and the external ping.
- **Proximity and whisper:** distances, broadcast range, and spectator interaction and possession.
- **Groups:** normal, open and isolated groups, with passwords.
- **Player states:** muted, disabled and disconnected, plus forced mute and deafen from permissions.
- **Commands:** `/voicechat [help|test|invite|join|leave]`, with group-name completion.
- **Permission nodes:** `voicechat.listen`, `voicechat.speak` and `voicechat.groups` (everyone by default), and `voicechat.admin` (permission level 2).
- **Config files:** `config/voicechat/voicechat-server.properties` and `translations.properties`, with the same keys, defaults and comments as SVC.

## Older clients

With `backwards_compatibility=true` in `voicechat-server.properties` (off by default, as in SVC), clients on compatibility version 18 (SVC 2.5.x, AES-CBC) and 20 (SVC 2.6.x) can join too, with their packets translated as SVC does. SVC calls this experimental and less secure: old clients send their player id instead of a connection id and skip the address check.

## Not ported

- **Java plugin API and its volume categories:** Horizon has no Java plugins, so the server never sends categories.
- **Proxy support** (Velocity/BungeeCord sniffing).
- **Integrated (singleplayer/LAN) servers:** voice runs on dedicated servers only.
- **IPv6 clients:** the wildcard bind is IPv4 only.
- **Quoted group names in `/voicechat join`:** Horizon has no quotable string argument, so a group name with spaces is joined by its UUID. SVC's own chat links already do this.

## How the open gaps were closed

- **Channel announcement.** When a player logs in, the mod sends `minecraft:register` with all 14 `voicechat:*` channels, as Paper and Fabric servers do. Horizon refuses `minecraft:` ids in `send_payload`, so this goes as a vanilla `minecraft:custom_payload` packet through `player_send_packet`, which refuses only `horizon:` channels.
- **Voice port and bind address.** These come from `server-port` and `server-ip` in `server.properties`. `horizon-server` rewrites that file from `server.toml` before every start, so it is exactly what the game binds. The mod reads it from the instance folder and falls back to the working directory.
- **Build pins.** `horizon-mod.toml` pins SDK `7ec3f5b46c` (2026-12-14) and mixins `4b21053b49`. `Cargo.lock` is pinned with `horizon-launcher native-lock`.
- **SDK.** `cargo horizon-mod build` fetched the SDK into `.horizon/sdk/`. The code compiles against it, and `cargo test` runs.

## Build and install

You need Rust 1.99.1 (the SDK's version), `cargo-horizon-mod` and the Horizon Launcher. Install `cargo-horizon-mod` from a Horizon checkout with `cargo install --locked --path crates/cargo-horizon-mod`.

```sh
cargo test                      # protocol, crypto, config and a real-UDP client test
cargo horizon-mod build         # packs target/horizon-mod/voicechat.hmod
```

On Windows with MSVC Rust, `build` packs the `.hmod` but cannot compile it locally. The SDK ships Windows libraries only for `windows-gnu`.

Dedicated-server SDK files exist only for Linux (`x86_64-unknown-linux-gnu-server`). On Windows, `native-build --server-output` stops with "Horizon has no game package for its system yet", so build the server on Linux or in WSL. This has been done in WSL Ubuntu 26.04 with launcher 0.2.110:

1. Install the Linux launcher (`horizon-launcher-linux-x86_64.tar.gz` from the `launcher@0.2.110` release). On a minimal Ubuntu it also needs `libxkbcommon-x11-0`.
2. Install the pinned nightly with `horizon-launcher install nightly-2026-12-13-7ec3f5b`. Then prepare it from an existing Minecraft 26.3 install: `horizon-launcher prepare --version nightly-2026-12-13-7ec3f5b --minecraft /mnt/c/Users/<you>/AppData/Roaming/.minecraft`.
3. Copy the server mod's own files (`Cargo.toml`, `Cargo.lock`, `horizon-mod.toml`, `src/`) to a path without spaces. Leave out `client/`, `e2e/` and `target/`: they are not part of this mod. Files copied from a Windows drive arrive executable, so run `chmod 644` on them: the launcher refuses executable files in a mod.
4. Build with `horizon-launcher native-build --server-output ~/voicechat-server --version nightly-2026-12-13-7ec3f5b --trust-native-code .` It takes about 16 s and produces `horizon-engine` with `libmod_voicechat.so`.

Smoke test: a throwaway offline server (`horizon-server init --eula ... --offline`, with `engine.path` set to the export) starts at 20 TPS. The log shows `[voicechat] Voice chat server started at port 24454`, the engine listens on UDP `0.0.0.0:24454`, `config/voicechat/` is written, and every `/voicechat` command registers.

Crypto uses RustCrypto (`aes-gcm`, `hmac`, `sha2`, `getrandom`), not `ring`. The prebuilt game already links `ring`'s C code, and a mod may not add a second copy of a native library.

To export a dedicated-server engine with the mod built in and point the server at it (see `docs/modding/src/how-to/native-mods/12-standalone-server-export.md`):

```sh
horizon-launcher native-build --server-output OUT --version <installed nightly> --trust-native-code .   # Linux only
horizon-server --dir SERVER config set engine.path=/abs/OUT/horizon-engine
```

Open UDP port 24454 (`port` in `config/voicechat/voicechat-server.properties`) on the firewall.

## Licensing and wording

Simple Voice Chat is "All Rights Reserved" (Max Henkel). This port copies none of its code, textures or text. The config comments, server messages and log lines are written in our own words. Only the translation keys, the config keys and defaults, and the network protocol stay identical, because real Simple Voice Chat clients depend on them. The client port follows the same rule: the same layout and behavior, drawn with our own textures.

## Client mod

`client/` is the voice client: a separate mod because a `side = "server"` mod may not listen on client hooks, and a client-only mod never blocks a join (like SVC's client, it is optional).

- **Connection** (SVC's `ClientVoicechatConnection`): asks for the secret when you join, reads the voice host as SVC does (empty, a bare port, or `host:port`), then authenticates over UDP, passes the connection check, echoes keep-alives and pings, and reconnects after ten missed keep-alives.
- **Screens:** V opens the voice chat menu (195x76) and its Settings button the settings screen (248x219), with SVC's layout on Horizon's mod screen and our own art (`client/assets/voicechat_client/textures/gui/`). The menu has mute, disable and hide-icons toggles. Settings has volume, mic boost, mic test with a level meter, push to talk or voice, rebinding push to talk, the voice level threshold, and positional sound. Settings also opens the microphone and speaker pickers. The Groups button opens SVC's group screens: the list to join (with a password screen for locked groups), create a group (name, optional password, normal/open/isolated), and your group's members with mute, disable, show-group-HUD and leave buttons. The group HUD lists your group's members at the top left. The faders button opens SVC's volumes screen: a Players tab with a search box and a 0-400% slider per player (with a live level bar), and an Other tab for sounds that aren't a player's voice; hovering a group member shows the same slider. Volumes are saved in SVC's `player-volumes.properties` and `category-volumes.properties`. The noise filter and automatic speech detection buttons work (see Microphone). The speaker picker has SVC's test-sound button on the chosen speaker. Player heads are the real skin faces with the hat layer, drawn through vanilla's player head text object.
- **Channels:** SVC's channels are plain plugin channels, so the client registers none. It reads `voicechat:secret` in the `client_packet` hook, and sends `minecraft:register` and its requests as vanilla `custom_payload` packets through `send_packet`. This works on Paper, Fabric and Horizon servers alike. Declaring them as Horizon payloads instead makes the game refuse the mod at load.
- **Microphone:** cpal 0.16 (the game's own version) captures the default or configured device, downmixes and resamples to 48 kHz mono, and cuts 20 ms frames. RNNoise (the pure-Rust `nnnoiseless` port) gives each frame a speech probability and, with `denoiser` on, removes background noise, as SVC's `MicrophoneProcessor`. Push to talk or voice activation: automatic (speech probability 0.5 and up, `voice_activity_detection`) or by peak dB against `voice_activation_threshold`, with SVC's deactivation delays, whisper, and the empty stop packet when you stop talking.
- **Opus:** `rusty-opus` 1.2.1, pure Rust and bit-exact with libopus both ways (tested), with the server's codec (VOIP, AUDIO or RESTRICTED_LOWDELAY) and MTU.
- **Playback:** one decoder per speaker. Packets that arrive out of order wait for the missing one, up to `audio_packet_threshold`, before it is given up and concealed (up to three frames). Each voice gathers `output_buffer_size` frames before it starts. Mixed through cpal. SVC's DeviceTracker: once a second the audio thread reopens a device that disappeared, or follows the system default or the chosen device when it changes or comes back. Proximity voice fades with OpenAL's linear distance model (SVC's) and pans left or right by where the speaker stands relative to your view; group voice plays unpanned.
- **Keys** (Options > Controls > Voice chat): push to talk and whisper (unbound, as in SVC), mute microphone (M), turn voice chat off or on (N). Mute and off are saved and sent to the server.
- **HUD:** our own 16x16 icons in SVC's order (not connected after a 5 s start-up, forced off, off, forced muted, muted, whispering, talking), at `hud_icon_pos_x`/`hud_icon_pos_y` scaled by `hud_icon_scale`. None in an unshared singleplayer world, as SVC.
- **Icons over heads:** next to other players' names, in SVC's order: whispering, talking, disconnected, in another group, forced off, off, forced muted, muted. Drawn in `render_player_post` as a camera-facing quad 0.5 above a standing player's name tag position.
- **First-run setup:** SVC's onboarding screens (introduction, skip, speaker, microphone, push to talk or voice activation, finish), shown by any voice chat key until done, with SVC's chat hint on joining. Ctrl+Alt+V starts it again.
- **Config:** `config/voicechat/voicechat-client.properties`, with all of SVC's keys and defaults (including `mute_on_join`, `show_nametag_icons`, `show_hud_icons`, `show_fake_players_disconnected`). Comments are ours.

Not in the client:

- **Recording** (`recording_destination`, `recording_quality`): SVC writes MP3 through the LAME C library, and a Horizon mod can't add a native C library.
- **Automatic gain control:** SVC's comes from the Speex C library. SVC hides the AGC button without Speex, and so do we; the mic boost slider is used instead.
- **Voice in singleplayer and LAN worlds** (`run_local_server`): the voice server is a separate server-side mod.
- **The Alt+V debug overlay.**
- **Kept only so the file matches SVC's:** `java_microphone_implementation`, `use_natives`, `macos_check_microphone_permission`, `freecam_mode` (Horizon has no freecam mods).
- **Name tag details:** the icon sits at a standing player's height (the hook doesn't say when a player crouches), and isn't drawn again see-through behind walls.

`client/src/proto.rs`, `secret.rs` and `props.rs` are copies of the server's: the mod packager takes only a mod's own `src/`, and the launcher refuses dependencies outside the mod. A test fails if they drift; after changing one, run `cp src/proto.rs src/secret.rs src/props.rs client/src/`.

### Building the client

The client builds on Windows (the SDK ships `windows-gnu` client files) into an instance:

```sh
cd client
horizon-launcher native-lock . --update-lock
horizon-launcher native-build --instance <instance> --version nightly-2026-12-13-7ec3f5b --trust-native-code .
```

`client/.horizon/sdk` must hold the pinned SDK (a copy of the server's works). Run `native-lock` only after the first `native-build` has fetched the mod tools. The launcher also refuses a lock whose graph differs from the game's: `num-traits` carries the `libm` feature in `Cargo.toml` for this, and `autocfg`, `toml_edit` and `indexmap` are pinned back to the game's versions with `cargo update --precise`. The build took 103 s and installed `native-7ec3f5b-05b05265b3a8` into a test instance.

In-game test (2026-12-17): the test instance joined the WSL test server, got the secret, authenticated over UDP and passed the connection check. The server logged the player as connected to voice chat. Start it with `play --instance <instance> --version <native build>`; without `--version` the launcher ran the plain nightly. WSL in NAT mode forwards `localhost` for TCP only, so join a WSL server by its own IP or the voice UDP never arrives.

Tests: `cargo test` in `client/` (protocol mirror, mixer, resampler, panning, levels), and `cargo test` in `e2e/`, where two client sessions connect to the real voice server over UDP and an Opus-encoded tone from one reaches the other's mixer, panned to the correct side.
