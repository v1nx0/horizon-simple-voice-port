//! SVC's backwards compatibility (`LegacyCompatibility`): lets 2.5.x (protocol 18) and 2.6.x
//! (protocol 20) clients join when `backwards_compatibility` is on. Their packets are
//! translated at the edges; everything inside the server stays in the current format.

use crate::proto::{channel, PlayerState, ToClient, Writer};
use crate::secret::Secret;
use uuid::Uuid;

pub const SUPPORTED: [i32; 2] = [18, 20];

/// Old clients send only `disabled` here (SVC's `LegacyUpdateStatePacket`).
pub const UPDATE_STATE: &str = "voicechat:update_state";
/// Protocol 18's player state channels (`LegacyPlayerStatePacket`, `LegacyPlayerStatesPacket`).
pub const PLAYER_STATE_V18: &str = channel::PLAYER_STATE_V18;
pub const PLAYER_STATES_V18: &str = channel::PLAYER_STATES_V18;

const AUTHENTICATE: u8 = 0x5;
const AUTHENTICATE_ACK: u8 = 0x6;
const KEEP_ALIVE: u8 = 0x8;
const CONNECTION_CHECK: u8 = 0x9;
const MIC: u8 = 0x1;

/// A plugin-channel packet in the client's format, or None to drop it. `name_of` finds an
/// online player's name (protocol 18 removes players by sending them as disconnected).
pub fn translate_outgoing(version: i32, packet: &ToClient, name_of: impl Fn(Uuid) -> Option<String>) -> Option<(&'static str, Vec<u8>)> {
    let mut w = Writer::default();
    let ch = match packet {
        ToClient::Secret(p) => {
            let (mut port, mut host) = (p.server_port, p.voice_host);
            // Protocol 18 can't take a bare port as the voice host: it goes as the server port.
            if version == 18 {
                if let Ok(v) = host.parse::<i32>() {
                    host = "";
                    if (1..=65535).contains(&v) {
                        port = v;
                    }
                }
            }
            w.raw(p.secret).i32(port).uuid(&p.player_uuid).u8(p.codec as u8).i32(p.mtu_size).f64(p.voice_chat_distance).i32(p.keep_alive);
            w.bool(p.groups_enabled).utf(host, 32767).bool(p.allow_recording);
            channel::SECRET
        }
        ToClient::PlayerState(s) => {
            write_state(&mut w, s);
            if version == 18 { PLAYER_STATE_V18 } else { channel::PLAYER_STATE }
        }
        ToClient::PlayerStates(all) => {
            w.i32(all.len() as i32);
            for s in all.iter() {
                write_state(&mut w, s);
            }
            if version == 18 { PLAYER_STATES_V18 } else { channel::PLAYER_STATES }
        }
        ToClient::RemovePlayerState(id) if version == 18 => {
            write_state(&mut w, &PlayerState::default_disconnected(*id, &name_of(*id)?));
            PLAYER_STATE_V18
        }
        other => return Some((other.channel(), other.encode())),
    };
    Some((ch, w.0))
}

/// `LegacyProtocolV20.writePlayerState`: no flags byte, no mute.
fn write_state(w: &mut Writer, s: &PlayerState) {
    w.bool(s.disabled_or_force_disabled()).bool(s.disconnected).uuid(&s.uuid).utf(&s.name, 32767).bool(s.group.is_some());
    if let Some(g) = &s.group {
        w.uuid(g);
    }
}

pub fn encrypt(version: i32, secret: &Secret, data: &[u8]) -> Vec<u8> {
    if version == 18 { secret.encrypt_cbc(data) } else { secret.encrypt(data) }
}

pub fn decrypt(version: i32, secret: &Secret, payload: &[u8]) -> Option<Vec<u8>> {
    if version == 18 { secret.decrypt_cbc(payload) } else { secret.decrypt(payload) }
}

/// An old client's decrypted voice packet in the current format: authentication drops the
/// player id and secret it carried, and the connection check gets the nonce old clients lack.
pub fn translate_incoming_voice(mut plain: Vec<u8>, nonce: impl FnOnce() -> [u8; 16]) -> Vec<u8> {
    match plain.first() {
        Some(&AUTHENTICATE) => vec![AUTHENTICATE],
        Some(&CONNECTION_CHECK) => {
            plain.extend_from_slice(&nonce());
            plain
        }
        _ => plain,
    }
}

/// The plain payload of a server voice packet for an old client: its auth ack has no nonce.
pub fn outgoing_voice(encoded: Vec<u8>) -> Vec<u8> {
    if encoded.first() == Some(&AUTHENTICATE_ACK) { vec![AUTHENTICATE_ACK] } else { encoded }
}

/// SVC's `notifyForcedState`: an old client doesn't know it's force muted or deafened, so the
/// server tells it over the hotbar when it tries to talk or listen.
pub fn forced_state_message(packet_id: Option<u8>, state: &PlayerState) -> Option<&'static str> {
    match packet_id? {
        MIC if state.force_muted => Some("message.voicechat.no_speak_permission"),
        KEEP_ALIVE if state.force_disabled => Some("message.voicechat.no_listen_permission"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::{Codec, SecretPacket, VoicePacket};

    #[test]
    fn old_clients_get_svc_legacy_bytes() {
        let secret = [7u8; 16];
        let pkt = |host| SecretPacket { secret: &secret, connection_id: Uuid::from_u128(9), server_port: 24454, player_uuid: Uuid::from_u128(2), codec: Codec::Voip, mtu_size: 1024, voice_chat_distance: 48.0, keep_alive: 1000, groups_enabled: true, voice_host: host, allow_recording: false };
        // No connection id: secret, port, player, codec, mtu, distance, keep alive, groups, host, recording.
        let (ch, v20) = translate_outgoing(20, &ToClient::Secret(pkt("25000")), |_| None).unwrap();
        assert_eq!((ch, v20.len()), (channel::SECRET, 16 + 4 + 16 + 1 + 4 + 8 + 4 + 1 + 6 + 1));
        assert_eq!(&v20[16..20], &24454i32.to_be_bytes());
        let (_, v18) = translate_outgoing(18, &ToClient::Secret(pkt("25000")), |_| None).unwrap();
        assert_eq!((&v18[16..20], v18.len()), (&25000i32.to_be_bytes()[..], 16 + 4 + 16 + 1 + 4 + 8 + 4 + 1 + 1 + 1));

        let mut s = PlayerState::default_disconnected(Uuid::from_u128(3), "Alex");
        (s.disconnected, s.force_disabled, s.group) = (false, true, Some(Uuid::from_u128(4)));
        let (ch, body) = translate_outgoing(18, &ToClient::PlayerState(&s), |_| None).unwrap();
        assert_eq!(ch, PLAYER_STATE_V18);
        assert_eq!(&body[..2], &[1, 0]);
        assert_eq!(body.len(), 2 + 16 + 5 + 1 + 16);
        let (ch, body) = translate_outgoing(18, &ToClient::RemovePlayerState(s.uuid), |_| Some("Alex".into())).unwrap();
        assert_eq!((ch, &body[..2]), (PLAYER_STATE_V18, &[0u8, 1][..]));
        assert!(translate_outgoing(18, &ToClient::RemovePlayerState(s.uuid), |_| None).is_none());
        assert_eq!(translate_outgoing(20, &ToClient::RemovePlayerState(s.uuid), |_| None).unwrap().0, channel::REMOVE_PLAYER_STATE);

        assert_eq!(translate_incoming_voice(vec![AUTHENTICATE, 1, 2, 3], || [0; 16]), vec![AUTHENTICATE]);
        assert_eq!(VoicePacket::decode(&translate_incoming_voice(vec![CONNECTION_CHECK], || [5; 16])), Ok(VoicePacket::ConnectionCheck { nonce: [5; 16] }));
        assert_eq!(outgoing_voice(VoicePacket::AuthenticateAck { nonce: [1; 16] }.encode()), vec![AUTHENTICATE_ACK]);
    }
}
