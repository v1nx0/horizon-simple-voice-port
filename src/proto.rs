//! Wire format of Simple Voice Chat (compatibility version 21): Minecraft's FriendlyByteBuf
//! encoding, the plugin-channel packets and the UDP voice packets.

use uuid::Uuid;

pub const COMPATIBILITY_VERSION: i32 = 21;
pub const MOD_COMPATIBLE_VERSION: &str = "2.7.x";
pub const MOD_NAME: &str = "Simple Voice Chat";
pub const MOD_VERSION: &str = "2.7.0-pre2+26.4";

pub const MAX_OPUS_PAYLOAD_SIZE: usize = 1275;
pub const MIN_MTU_SIZE: i32 = 512;
pub const MAX_MTU_SIZE: i32 = 2048;
pub const MAX_VOICE_CHAT_PACKET_SIZE: usize = 2048;
pub const NONCE_SIZE_BYTES: usize = 16;
pub const SECRET_SIZE_BYTES: usize = 16;
pub const MAGIC_BYTE: u8 = 0xFF;
pub const MAX_GROUP_NAME_LENGTH: usize = 24;
pub const MAX_GROUP_PASSWORD_LENGTH: usize = 256;

#[derive(Debug, PartialEq, Eq)]
pub struct DecodeError;

pub type R<T> = Result<T, DecodeError>;

/// Reads a byte slice, mirroring FriendlyByteBuf's read methods.
pub struct ByteReader<'a> {
    buf: &'a [u8],
}

impl<'a> ByteReader<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        Self { buf }
    }
    pub fn remaining(&self) -> usize {
        self.buf.len()
    }
    pub fn bytes(&mut self, n: usize) -> R<&'a [u8]> {
        if self.buf.len() < n {
            return Err(DecodeError);
        }
        let (a, b) = self.buf.split_at(n);
        self.buf = b;
        Ok(a)
    }
    fn arr<const N: usize>(&mut self) -> R<[u8; N]> {
        Ok(self.bytes(N)?.try_into().unwrap())
    }
    pub fn u8(&mut self) -> R<u8> {
        Ok(self.arr::<1>()?[0])
    }
    pub fn bool(&mut self) -> R<bool> {
        Ok(self.u8()? != 0)
    }
    pub fn i16(&mut self) -> R<i16> {
        Ok(i16::from_be_bytes(self.arr()?))
    }
    pub fn i32(&mut self) -> R<i32> {
        Ok(i32::from_be_bytes(self.arr()?))
    }
    pub fn i64(&mut self) -> R<i64> {
        Ok(i64::from_be_bytes(self.arr()?))
    }
    pub fn f32(&mut self) -> R<f32> {
        Ok(f32::from_be_bytes(self.arr()?))
    }
    pub fn f64(&mut self) -> R<f64> {
        Ok(f64::from_be_bytes(self.arr()?))
    }
    pub fn uuid(&mut self) -> R<Uuid> {
        Ok(Uuid::from_bytes(self.arr()?))
    }
    pub fn varint(&mut self) -> R<i32> {
        let mut value: u32 = 0;
        for i in 0..5 {
            let b = self.u8()?;
            value |= ((b & 0x7F) as u32) << (7 * i);
            if b & 0x80 == 0 {
                return Ok(value as i32);
            }
        }
        Err(DecodeError)
    }
    pub fn byte_array(&mut self, max: usize) -> R<Vec<u8>> {
        let len = self.varint()?;
        if len < 0 || len as usize > max {
            return Err(DecodeError);
        }
        Ok(self.bytes(len as usize)?.to_vec())
    }
    /// FriendlyByteBuf.readUtf(max): byte length at most max*3, char (UTF-16) length at most max.
    pub fn utf(&mut self, max: usize) -> R<String> {
        let len = self.varint()?;
        if len < 0 || len as usize > max * 3 {
            return Err(DecodeError);
        }
        let s = std::str::from_utf8(self.bytes(len as usize)?).map_err(|_| DecodeError)?;
        if s.encode_utf16().count() > max {
            return Err(DecodeError);
        }
        Ok(s.to_owned())
    }
}

/// Writer mirroring FriendlyByteBuf's write methods.
#[derive(Default)]
pub struct Writer(pub Vec<u8>);

impl Writer {
    pub fn u8(&mut self, v: u8) -> &mut Self {
        self.0.push(v);
        self
    }
    pub fn bool(&mut self, v: bool) -> &mut Self {
        self.u8(v as u8)
    }
    pub fn i16(&mut self, v: i16) -> &mut Self {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }
    pub fn i32(&mut self, v: i32) -> &mut Self {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }
    pub fn i64(&mut self, v: i64) -> &mut Self {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }
    pub fn f32(&mut self, v: f32) -> &mut Self {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }
    pub fn f64(&mut self, v: f64) -> &mut Self {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }
    pub fn raw(&mut self, v: &[u8]) -> &mut Self {
        self.0.extend_from_slice(v);
        self
    }
    pub fn uuid(&mut self, v: &Uuid) -> &mut Self {
        self.raw(v.as_bytes())
    }
    pub fn varint(&mut self, v: i32) -> &mut Self {
        let mut v = v as u32;
        loop {
            if v & !0x7F == 0 {
                self.0.push(v as u8);
                return self;
            }
            self.0.push((v as u8 & 0x7F) | 0x80);
            v >>= 7;
        }
    }
    pub fn byte_array(&mut self, v: &[u8]) -> &mut Self {
        self.varint(v.len() as i32).raw(v)
    }
    /// Callers only pass strings already within `max` (validated on input or built by us);
    /// truncation keeps a bad one from producing an undecodable packet.
    pub fn utf(&mut self, s: &str, max: usize) -> &mut Self {
        let s: String = if s.encode_utf16().count() > max { s.chars().take(max).collect() } else { s.to_owned() };
        self.byte_array(s.as_bytes())
    }
}

// ---------------------------------------------------------------- plugin channel packets

/// Channel ids, as registered by SVC's NetManager.
pub mod channel {
    pub const SECRET: &str = "voicechat:secret";
    pub const REQUEST_SECRET: &str = "voicechat:request_secret";
    pub const PLAYER_STATE: &str = "voicechat:state";
    pub const PLAYER_STATES: &str = "voicechat:states";
    pub const REMOVE_PLAYER_STATE: &str = "voicechat:remove_state";
    pub const UPDATE_STATE: &str = "voicechat:client_state";
    pub const JOIN_GROUP: &str = "voicechat:set_group";
    pub const JOINED_GROUP: &str = "voicechat:joined_group";
    pub const CREATE_GROUP: &str = "voicechat:create_group";
    pub const LEAVE_GROUP: &str = "voicechat:leave_group";
    pub const ADD_GROUP: &str = "voicechat:add_group";
    pub const REMOVE_GROUP: &str = "voicechat:remove_group";
    pub const ADD_CATEGORY: &str = "voicechat:add_category";
    pub const REMOVE_CATEGORY: &str = "voicechat:remove_category";
    /// Protocols 17 and 18 (SVC 2.4.x, 2.5.x) send states here, in protocol 20's layout.
    pub const PLAYER_STATE_V18: &str = "voicechat:player_state";
    pub const PLAYER_STATES_V18: &str = "voicechat:player_states";
    /// Channels the client sends on.
    pub const TO_SERVER: [&str; 5] = [REQUEST_SECRET, UPDATE_STATE, JOIN_GROUP, CREATE_GROUP, LEAVE_GROUP];
    /// Channels the server only sends on.
    pub const TO_CLIENT: [&str; 9] =
        [SECRET, PLAYER_STATE, PLAYER_STATES, REMOVE_PLAYER_STATE, JOINED_GROUP, ADD_GROUP, REMOVE_GROUP, ADD_CATEGORY, REMOVE_CATEGORY];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GroupType {
    Normal,
    Open,
    Isolated,
}

impl GroupType {
    pub fn from_i16(i: i16) -> Self {
        match i {
            1 => Self::Open,
            2 => Self::Isolated,
            _ => Self::Normal,
        }
    }
    pub fn to_i16(self) -> i16 {
        match self {
            Self::Normal => 0,
            Self::Open => 1,
            Self::Isolated => 2,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlayerState {
    pub uuid: Uuid,
    pub name: String,
    pub muted: bool,
    pub force_muted: bool,
    pub disabled: bool,
    pub force_disabled: bool,
    pub disconnected: bool,
    pub group: Option<Uuid>,
}

impl PlayerState {
    pub fn default_disconnected(uuid: Uuid, name: &str) -> Self {
        Self { uuid, name: name.to_owned(), muted: false, force_muted: false, disabled: false, force_disabled: false, disconnected: true, group: None }
    }
    pub fn disabled_or_force_disabled(&self) -> bool {
        self.disabled || self.force_disabled
    }
    pub fn write(&self, w: &mut Writer) {
        let flags = (self.muted as u8)
            | (self.force_muted as u8) << 1
            | (self.disabled as u8) << 2
            | (self.force_disabled as u8) << 3
            | (self.disconnected as u8) << 4
            | (self.group.is_some() as u8) << 5;
        w.u8(flags).uuid(&self.uuid).utf(&self.name, 256);
        if let Some(g) = &self.group {
            w.uuid(g);
        }
    }
    /// `LegacyProtocolV20.writePlayerState` (SVC 2.6.x): two booleans, no mute.
    pub fn read_legacy(r: &mut ByteReader) -> R<Self> {
        let (disabled, disconnected, uuid, name) = (r.bool()?, r.bool()?, r.uuid()?, r.utf(256)?);
        let group = if r.bool()? { Some(r.uuid()?) } else { None };
        Ok(Self { uuid, name, muted: false, force_muted: false, disabled, force_disabled: false, disconnected, group })
    }
    pub fn read(r: &mut ByteReader) -> R<Self> {
        let f = r.u8()?;
        let bit = |o: u8| f & (1 << o) != 0;
        let uuid = r.uuid()?;
        let name = r.utf(256)?;
        let group = if bit(5) { Some(r.uuid()?) } else { None };
        Ok(Self { uuid, name, muted: bit(0), force_muted: bit(1), disabled: bit(2), force_disabled: bit(3), disconnected: bit(4), group })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ClientGroup {
    pub id: Uuid,
    pub name: String,
    pub has_password: bool,
    pub persistent: bool,
    pub hidden: bool,
    pub kind: GroupType,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    Voip,
    Audio,
    RestrictedLowdelay,
}

impl Codec {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "VOIP" => Some(Self::Voip),
            "AUDIO" => Some(Self::Audio),
            "RESTRICTED_LOWDELAY" => Some(Self::RestrictedLowdelay),
            _ => None,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Voip => "VOIP",
            Self::Audio => "AUDIO",
            Self::RestrictedLowdelay => "RESTRICTED_LOWDELAY",
        }
    }
}

pub struct SecretPacket<'a> {
    pub secret: &'a [u8; SECRET_SIZE_BYTES],
    pub connection_id: Uuid,
    pub server_port: i32,
    pub player_uuid: Uuid,
    pub codec: Codec,
    pub mtu_size: i32,
    pub voice_chat_distance: f64,
    pub keep_alive: i32,
    pub groups_enabled: bool,
    pub voice_host: &'a str,
    pub allow_recording: bool,
}

/// Server-to-client plugin channel packets.
pub enum ToClient<'a> {
    Secret(SecretPacket<'a>),
    PlayerState(&'a PlayerState),
    PlayerStates(&'a [PlayerState]),
    RemovePlayerState(Uuid),
    JoinedGroup { group: Option<Uuid>, wrong_password: bool },
    AddGroup(&'a ClientGroup),
    RemoveGroup(Uuid),
}

impl ToClient<'_> {
    pub fn channel(&self) -> &'static str {
        match self {
            Self::Secret(_) => channel::SECRET,
            Self::PlayerState(_) => channel::PLAYER_STATE,
            Self::PlayerStates(_) => channel::PLAYER_STATES,
            Self::RemovePlayerState(_) => channel::REMOVE_PLAYER_STATE,
            Self::JoinedGroup { .. } => channel::JOINED_GROUP,
            Self::AddGroup(_) => channel::ADD_GROUP,
            Self::RemoveGroup(_) => channel::REMOVE_GROUP,
        }
    }
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::default();
        match self {
            Self::Secret(p) => {
                w.raw(p.secret)
                    .uuid(&p.connection_id)
                    .i32(p.server_port)
                    .uuid(&p.player_uuid)
                    .u8(p.codec as u8)
                    .i32(p.mtu_size)
                    .f64(p.voice_chat_distance)
                    .i32(p.keep_alive)
                    .bool(p.groups_enabled)
                    .utf(p.voice_host, 32767)
                    .bool(p.allow_recording);
            }
            Self::PlayerState(s) => s.write(&mut w),
            Self::PlayerStates(states) => {
                w.i32(states.len() as i32);
                for s in states.iter() {
                    s.write(&mut w);
                }
            }
            Self::RemovePlayerState(id) | Self::RemoveGroup(id) => {
                w.uuid(id);
            }
            Self::JoinedGroup { group, wrong_password } => {
                w.bool(group.is_some());
                if let Some(g) = group {
                    w.uuid(g);
                }
                w.bool(*wrong_password);
            }
            Self::AddGroup(g) => {
                w.uuid(&g.id).utf(&g.name, MAX_GROUP_NAME_LENGTH).bool(g.has_password).bool(g.persistent).bool(g.hidden).i16(g.kind.to_i16());
            }
        }
        w.0
    }
}

/// A plugin's volume category (SVC's `VolumeCategoryImpl`).
#[derive(Clone, Debug, PartialEq)]
pub struct VolumeCategory {
    pub id: String,
    pub name: String,
    pub name_key: Option<String>,
    pub description: Option<String>,
    pub description_key: Option<String>,
    /// 16x16 ARGB pixels, `icon[x * 16 + y]` as SVC sends them.
    pub icon: Option<Vec<u32>>,
    pub parent: Option<String>,
}

/// SVC's category id rule, `^[a-z_]{1,16}$`.
pub fn valid_category_id(s: &str) -> bool {
    (1..=16).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
}

/// A category id as a fixed `Copy` value, zero padded.
pub type CategoryId = [u8; 16];

pub fn category_id(s: &str) -> Option<CategoryId> {
    let mut id = [0; 16];
    valid_category_id(s).then(|| {
        id[..s.len()].copy_from_slice(s.as_bytes());
        id
    })
}

pub fn category_str(id: &CategoryId) -> &str {
    std::str::from_utf8(&id[..id.iter().position(|b| *b == 0).unwrap_or(16)]).unwrap_or("")
}

impl VolumeCategory {
    /// `version`: the server's protocol; 18 and older have no translation keys.
    pub fn read(r: &mut ByteReader, version: i32) -> R<Self> {
        let opt = |r: &mut ByteReader, max| -> R<Option<String>> { if r.bool()? { Ok(Some(r.utf(max)?)) } else { Ok(None) } };
        let (id, name) = (r.utf(16)?, r.utf(16)?);
        // Before 21 these strings may be 32767 long.
        let max = if version < COMPATIBILITY_VERSION { 32767 } else { 256 };
        let (name_key, description, description_key) =
            if version < 20 { (None, opt(r, max)?, None) } else { (opt(r, max)?, opt(r, max)?, opt(r, max)?) };
        let icon = if r.bool()? { Some((0..256).map(|_| r.i32().map(|v| v as u32)).collect::<R<_>>()?) } else { None };
        // Protocol 20 categories end at the icon.
        let parent = if r.remaining() == 0 { None } else { opt(r, 16)? };
        // SVC's constructor rejects bad ids, which fails the packet.
        if !valid_category_id(&id) || parent.as_deref().is_some_and(|p| !valid_category_id(p)) {
            return Err(DecodeError);
        }
        Ok(Self { id, name, name_key, description, description_key, icon, parent })
    }
    pub fn write(&self, w: &mut Writer) {
        let opt = |w: &mut Writer, s: &Option<String>, max| {
            w.bool(s.is_some());
            if let Some(s) = s {
                w.utf(s, max);
            }
        };
        w.utf(&self.id, 16).utf(&self.name, 16);
        opt(w, &self.name_key, 256);
        opt(w, &self.description, 256);
        opt(w, &self.description_key, 256);
        w.bool(self.icon.is_some());
        for px in self.icon.iter().flatten() {
            w.i32(*px as i32);
        }
        opt(w, &self.parent, 16);
    }
}

/// Server-to-client packets as a client reads them (the secret is [`InitData`]).
#[derive(Debug, PartialEq)]
pub enum FromServer {
    PlayerState(PlayerState),
    PlayerStates(Vec<PlayerState>),
    RemovePlayerState(Uuid),
    JoinedGroup { group: Option<Uuid>, wrong_password: bool },
    AddGroup(ClientGroup),
    RemoveGroup(Uuid),
    AddCategory(VolumeCategory),
    RemoveCategory(String),
}

impl FromServer {
    /// `decode` in the expected version, or in the other layout (21's or 20's) when that fits
    /// better: before the secret the server's version is a guess.
    pub fn decode_either(channel_id: &str, body: &[u8], version: i32) -> R<Option<Self>> {
        // A state in the wrong layout can decode, but its name comes out empty or with the name's
        // length in it. A real player may have no name too, so the reading with fewer of those wins.
        let odd = |m: &R<Option<Self>>| {
            let states = match m {
                Ok(Some(Self::PlayerState(s))) => std::slice::from_ref(s),
                Ok(Some(Self::PlayerStates(all))) => all,
                Ok(_) => &[],
                Err(_) => return usize::MAX,
            };
            states.iter().filter(|s| s.name.is_empty() || s.name.contains(char::is_control)).count()
        };
        let first = Self::decode(channel_id, body, version);
        if odd(&first) == 0 {
            return first;
        }
        let other = Self::decode(channel_id, body, if version == COMPATIBILITY_VERSION { 20 } else { COMPATIBILITY_VERSION });
        if odd(&other) < odd(&first) { other } else { first }
    }

    /// None for a channel this enum doesn't cover. `version`: the server's protocol (17 to 21).
    pub fn decode(channel_id: &str, body: &[u8], version: i32) -> R<Option<Self>> {
        let r = &mut ByteReader::new(body);
        let state = if version < COMPATIBILITY_VERSION { PlayerState::read_legacy } else { PlayerState::read };
        Ok(Some(match channel_id {
            // Protocol 18 also marks a player who left as disconnected, like one without voice chat.
            channel::PLAYER_STATE_V18 => Self::PlayerState(PlayerState::read_legacy(r)?),
            channel::PLAYER_STATE => Self::PlayerState(state(r)?),
            channel::PLAYER_STATES | channel::PLAYER_STATES_V18 => {
                let state = if channel_id == channel::PLAYER_STATES_V18 { PlayerState::read_legacy } else { state };
                let n = r.i32()?;
                // Each state is at least 18 bytes: a count past what's left is a bad packet.
                if n < 0 || n as usize > body.len() / 18 {
                    return Err(DecodeError);
                }
                Self::PlayerStates((0..n).map(|_| state(r)).collect::<R<_>>()?)
            }
            channel::REMOVE_PLAYER_STATE => Self::RemovePlayerState(r.uuid()?),
            channel::JOINED_GROUP => {
                let group = if r.bool()? { Some(r.uuid()?) } else { None };
                Self::JoinedGroup { group, wrong_password: r.bool()? }
            }
            // Before 21 names may be 512 long; protocol 17 (SVC 2.4.x) has no hidden flag.
            channel::ADD_GROUP => Self::AddGroup(ClientGroup {
                id: r.uuid()?,
                name: r.utf(if version < COMPATIBILITY_VERSION { 512 } else { MAX_GROUP_NAME_LENGTH })?,
                has_password: r.bool()?,
                persistent: r.bool()?,
                hidden: version > 17 && r.bool()?,
                kind: GroupType::from_i16(r.i16()?),
            }),
            channel::REMOVE_GROUP => Self::RemoveGroup(r.uuid()?),
            channel::ADD_CATEGORY => Self::AddCategory(VolumeCategory::read(r, version)?),
            channel::REMOVE_CATEGORY => Self::RemoveCategory(r.utf(16)?),
            _ => return Ok(None),
        }))
    }
}

/// Client-to-server plugin channel packets.
#[derive(Debug, PartialEq)]
pub enum ToServer {
    RequestSecret { compatibility_version: i32 },
    UpdateState { muted: bool, disabled: bool },
    JoinGroup { group: Uuid, password: Option<String> },
    CreateGroup { name: String, password: Option<String>, kind: GroupType },
    LeaveGroup,
}

impl ToServer {
    pub fn decode(channel_id: &str, body: &[u8]) -> R<Self> {
        let r = &mut ByteReader::new(body);
        Ok(match channel_id {
            channel::REQUEST_SECRET => Self::RequestSecret { compatibility_version: r.i32()? },
            channel::UPDATE_STATE => Self::UpdateState { muted: r.bool()?, disabled: r.bool()? },
            channel::JOIN_GROUP => {
                let group = r.uuid()?;
                let password = if r.bool()? { Some(r.utf(MAX_GROUP_PASSWORD_LENGTH)?) } else { None };
                Self::JoinGroup { group, password }
            }
            channel::CREATE_GROUP => {
                let name = r.utf(MAX_GROUP_NAME_LENGTH)?;
                let password = if r.bool()? { Some(r.utf(MAX_GROUP_PASSWORD_LENGTH)?) } else { None };
                Self::CreateGroup { name, password, kind: GroupType::from_i16(r.i16()?) }
            }
            channel::LEAVE_GROUP => Self::LeaveGroup,
            _ => return Err(DecodeError),
        })
    }
    pub fn channel(&self) -> &'static str {
        match self {
            Self::RequestSecret { .. } => channel::REQUEST_SECRET,
            Self::UpdateState { .. } => channel::UPDATE_STATE,
            Self::JoinGroup { .. } => channel::JOIN_GROUP,
            Self::CreateGroup { .. } => channel::CREATE_GROUP,
            Self::LeaveGroup => channel::LEAVE_GROUP,
        }
    }
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::default();
        let password = |w: &mut Writer, p: &Option<String>| {
            w.bool(p.is_some());
            if let Some(p) = p {
                w.utf(p, MAX_GROUP_PASSWORD_LENGTH);
            }
        };
        match self {
            Self::RequestSecret { compatibility_version } => {
                w.i32(*compatibility_version);
            }
            Self::UpdateState { muted, disabled } => {
                w.bool(*muted).bool(*disabled);
            }
            Self::JoinGroup { group, password: p } => {
                w.uuid(group);
                password(&mut w, p);
            }
            Self::CreateGroup { name, password: p, kind } => {
                w.utf(name, MAX_GROUP_NAME_LENGTH);
                password(&mut w, p);
                w.i16(kind.to_i16());
            }
            Self::LeaveGroup => {}
        }
        w.0
    }
}

/// The secret packet as the client reads it (`InitializationData`).
#[derive(Clone, Debug, PartialEq)]
pub struct InitData {
    pub secret: [u8; SECRET_SIZE_BYTES],
    pub connection_id: Uuid,
    pub server_port: i32,
    pub player_uuid: Uuid,
    pub codec: Codec,
    pub mtu_size: i32,
    pub voice_chat_distance: f64,
    pub keep_alive: i32,
    pub groups_enabled: bool,
    pub voice_host: String,
    pub allow_recording: bool,
    /// The server sent SVC 2.6.x's secret (protocol 20, `LegacyProtocolV20`): no connection id,
    /// the player id stands in for it, and the voice handshake has no nonce.
    pub legacy: bool,
    /// The server speaks protocol 18 or older (SVC 2.4.x, 2.5.x): the same secret layout as 20,
    /// but voice packets use AES/CBC. The layout can't tell: the caller sets this.
    pub cbc: bool,
    /// Protocol 17 (SVC 2.4.x): sound packets have no channel id. The caller sets this too.
    pub no_channel_ids: bool,
}

impl InitData {
    pub fn decode(body: &[u8]) -> R<Self> {
        Self::read(body, false).or_else(|_| Self::read(body, true))
    }

    fn read(body: &[u8], legacy: bool) -> R<Self> {
        let r = &mut ByteReader::new(body);
        let secret = r.bytes(SECRET_SIZE_BYTES)?.try_into().unwrap();
        let connection_id = if legacy { None } else { Some(r.uuid()?) };
        let (server_port, player_uuid) = (r.i32()?, r.uuid()?);
        let init = Self {
            secret,
            connection_id: connection_id.unwrap_or(player_uuid),
            server_port,
            player_uuid,
            codec: match r.u8()? {
                0 => Codec::Voip,
                1 => Codec::Audio,
                2 => Codec::RestrictedLowdelay,
                _ => return Err(DecodeError),
            },
            mtu_size: r.i32()?.clamp(MIN_MTU_SIZE, MAX_MTU_SIZE),
            voice_chat_distance: r.f64()?,
            keep_alive: r.i32()?,
            groups_enabled: r.bool()?,
            voice_host: r.utf(32767)?,
            allow_recording: r.bool()?,
            legacy,
            cbc: false,
            no_channel_ids: false,
        };
        // A whole packet or none: the two layouts differ by 16 bytes.
        if r.remaining() != 0 {
            return Err(DecodeError);
        }
        Ok(init)
    }

    /// Where the voice server is: `voice_host` may be empty (the game server's host and the
    /// advertised port), a bare port, or `host[:port]` (SVC's `parseAddress`).
    pub fn voice_address(&self, game_host: &str) -> (String, u16) {
        let mut host = game_host.to_owned();
        let mut port = self.server_port as u16;
        let v = self.voice_host.trim();
        if v.is_empty() {
            return (host, port);
        }
        if let Ok(p) = v.parse::<i64>() {
            if (1..=65535).contains(&p) {
                port = p as u16;
            }
            return (host, port);
        }
        let (h, p) = split_host_port(v);
        if !h.is_empty() {
            host = h.to_owned();
        }
        if let Some(p) = p.and_then(|p| p.parse::<u16>().ok()).filter(|p| *p > 0) {
            port = p;
        }
        (host, port)
    }
}

/// `host`, `host:port`, `[v6]` or `[v6]:port`; a bare IPv6 address has no port.
pub fn split_host_port(s: &str) -> (&str, Option<&str>) {
    if let Some(rest) = s.strip_prefix('[') {
        let Some((h, tail)) = rest.split_once(']') else { return (s, None) };
        return (h, tail.strip_prefix(':'));
    }
    match s.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') => (h, Some(p)),
        _ => (s, None),
    }
}

/// `^[^\p{C}\s][^\p{C}]{0,23}$`
pub fn valid_group_name(s: &str) -> bool {
    let n = s.encode_utf16().count();
    let mut chars = s.chars();
    matches!(chars.next(), Some(c) if !is_other(c) && !c.is_whitespace()) && n <= MAX_GROUP_NAME_LENGTH && chars.all(|c| !is_other(c))
}

/// `^[^\p{C}]{1,256}$`
pub fn valid_group_password(s: &str) -> bool {
    let n = s.encode_utf16().count();
    (1..=MAX_GROUP_PASSWORD_LENGTH).contains(&n) && s.chars().all(|c| !is_other(c))
}

/// Approximates Unicode category C (control, format, private use, unassigned/surrogate).
/// shortcut: covers Cc, common Cf and private use only, upgrade with a Unicode table crate if exotic names matter.
fn is_other(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{AD}' | '\u{600}'..='\u{605}' | '\u{61C}' | '\u{6DD}' | '\u{70F}' | '\u{180E}' | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{206F}' | '\u{FEFF}' | '\u{FFF9}'..='\u{FFFB}')
        || matches!(c, '\u{E000}'..='\u{F8FF}' | '\u{F0000}'..='\u{FFFFD}' | '\u{100000}'..='\u{10FFFD}')
}

// ---------------------------------------------------------------- UDP voice packets

#[derive(Debug, PartialEq)]
pub enum VoicePacket {
    Mic { data: Vec<u8>, sequence_number: i64, whispering: bool },
    PlayerSound { channel_id: Uuid, sender: Uuid, data: Vec<u8>, sequence_number: i64, whispering: bool, distance: f32, category: Option<String> },
    GroupSound { channel_id: Uuid, sender: Uuid, data: Vec<u8>, sequence_number: i64, category: Option<String> },
    LocationSound { channel_id: Uuid, sender: Uuid, location: [f64; 3], data: Vec<u8>, sequence_number: i64, distance: f32, category: Option<String> },
    Authenticate,
    AuthenticateAck { nonce: [u8; NONCE_SIZE_BYTES] },
    Ping { id: Uuid, timestamp: i64 },
    KeepAlive,
    ConnectionCheck { nonce: [u8; NONCE_SIZE_BYTES] },
    ConnectionCheckAck,
}

const WHISPER_MASK: u8 = 0b1;
const HAS_CATEGORY_MASK: u8 = 0b10;

impl VoicePacket {
    /// Time to live in ms, after which a queued packet is dropped.
    pub fn ttl(&self) -> u64 {
        match self {
            Self::Mic { .. } => 500,
            _ => 10_000,
        }
    }

    pub fn data_len(&self) -> usize {
        match self {
            Self::PlayerSound { data, .. } | Self::GroupSound { data, .. } | Self::LocationSound { data, .. } | Self::Mic { data, .. } => data.len(),
            _ => 0,
        }
    }

    /// The unencrypted payload: type byte then fields.
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::default();
        // The flags byte, then the category if there is one.
        let tail = |w: &mut Writer, flags: u8, category: &Option<String>| {
            w.u8(flags | if category.is_some() { HAS_CATEGORY_MASK } else { 0 });
            if let Some(c) = category {
                w.utf(c, 16);
            }
        };
        match self {
            Self::Mic { data, sequence_number, whispering } => {
                w.u8(0x1).byte_array(data).i64(*sequence_number).bool(*whispering);
            }
            Self::PlayerSound { channel_id, sender, data, sequence_number, whispering, distance, category } => {
                w.u8(0x2).uuid(channel_id).uuid(sender).byte_array(data).i64(*sequence_number).f32(*distance);
                tail(&mut w, if *whispering { WHISPER_MASK } else { 0 }, category);
            }
            Self::GroupSound { channel_id, sender, data, sequence_number, category } => {
                w.u8(0x3).uuid(channel_id).uuid(sender).byte_array(data).i64(*sequence_number);
                tail(&mut w, 0, category);
            }
            Self::LocationSound { channel_id, sender, location, data, sequence_number, distance, category } => {
                w.u8(0x4).uuid(channel_id).uuid(sender).f64(location[0]).f64(location[1]).f64(location[2]);
                w.byte_array(data).i64(*sequence_number).f32(*distance);
                tail(&mut w, 0, category);
            }
            Self::Authenticate => {
                w.u8(0x5);
            }
            Self::AuthenticateAck { nonce } => {
                w.u8(0x6).raw(nonce);
            }
            Self::Ping { id, timestamp } => {
                w.u8(0x7).uuid(id).i64(*timestamp);
            }
            Self::KeepAlive => {
                w.u8(0x8);
            }
            Self::ConnectionCheck { nonce } => {
                w.u8(0x9).raw(nonce);
            }
            Self::ConnectionCheckAck => {
                w.u8(0xA);
            }
        }
        w.0
    }

    /// Protocol 17's (SVC 2.4.x) sounds name only the sender, which stands in for the channel.
    pub fn decode_v17(payload: &[u8]) -> R<Self> {
        match payload {
            [2..=4, rest @ ..] if rest.len() >= 16 => Self::decode(&[&payload[..17], rest].concat()),
            _ => Self::decode(payload),
        }
    }

    pub fn decode(payload: &[u8]) -> R<Self> {
        let r = &mut ByteReader::new(payload);
        let category = |r: &mut ByteReader, flags: u8| -> R<Option<String>> { if flags & HAS_CATEGORY_MASK != 0 { Ok(Some(r.utf(16)?)) } else { Ok(None) } };
        Ok(match r.u8()? {
            0x1 => Self::Mic { data: r.byte_array(MAX_OPUS_PAYLOAD_SIZE)?, sequence_number: r.i64()?, whispering: r.bool()? },
            0x2 => {
                let (channel_id, sender, data, sequence_number, distance) = (r.uuid()?, r.uuid()?, r.byte_array(MAX_OPUS_PAYLOAD_SIZE)?, r.i64()?, r.f32()?);
                let f = r.u8()?;
                Self::PlayerSound { channel_id, sender, data, sequence_number, whispering: f & WHISPER_MASK != 0, distance, category: category(r, f)? }
            }
            0x3 => {
                let (channel_id, sender, data, sequence_number) = (r.uuid()?, r.uuid()?, r.byte_array(MAX_OPUS_PAYLOAD_SIZE)?, r.i64()?);
                let f = r.u8()?;
                Self::GroupSound { channel_id, sender, data, sequence_number, category: category(r, f)? }
            }
            0x4 => {
                let (channel_id, sender) = (r.uuid()?, r.uuid()?);
                let location = [r.f64()?, r.f64()?, r.f64()?];
                let (data, sequence_number, distance) = (r.byte_array(MAX_OPUS_PAYLOAD_SIZE)?, r.i64()?, r.f32()?);
                let f = r.u8()?;
                Self::LocationSound { channel_id, sender, location, data, sequence_number, distance, category: category(r, f)? }
            }
            0x5 => Self::Authenticate,
            // Protocol 20's ack has no nonce.
            0x6 if r.remaining() == 0 => Self::AuthenticateAck { nonce: [0; NONCE_SIZE_BYTES] },
            0x6 => Self::AuthenticateAck { nonce: r.bytes(NONCE_SIZE_BYTES)?.try_into().unwrap() },
            0x7 => Self::Ping { id: r.uuid()?, timestamp: r.i64()? },
            0x8 => Self::KeepAlive,
            0x9 => Self::ConnectionCheck { nonce: r.bytes(NONCE_SIZE_BYTES)?.try_into().unwrap() },
            0xA => Self::ConnectionCheckAck,
            _ => return Err(DecodeError),
        })
    }
}

#[cfg(test)]
mod legacy_tests {
    use super::*;

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    /// Bytes a protocol 20 server (Donut SMP) sent.
    #[test]
    fn reads_protocol_20() {
        let init = InitData::decode(&unhex("6c53549ebd9f4272acfb79f3c53003960000d902e9de9b6be45341cf8a6b53c8b201586400000004004052c0000000000000007530010e3137322e36352e3230302e31393801")).unwrap();
        assert!(init.legacy);
        assert_eq!((init.server_port, init.mtu_size, init.voice_chat_distance, init.keep_alive), (55554, 1024, 75.0, 30000));
        assert_eq!((init.connection_id, init.voice_host.as_str(), init.allow_recording), (init.player_uuid, "172.65.200.198", true));
        let state = unhex("0000ddac4232976849729f03c92cdfdefa780c50726f47616d657231303535010466a790b5ed44409737688e2456ffbd");
        let Ok(Some(FromServer::PlayerState(s))) = FromServer::decode(channel::PLAYER_STATE, &state, 20) else { panic!() };
        assert_eq!((s.name.as_str(), s.disabled, s.group.is_some()), ("ProGamer1055", false, true));
        assert_eq!(VoicePacket::decode(&[0x6]), Ok(VoicePacket::AuthenticateAck { nonce: [0; 16] }));
    }

    /// A 2.6 state as Donut SMP sent it after accepting a request as 21: unreadable as 21, whole as 20.
    #[test]
    fn reads_donut_2_6_state() {
        let hex = "000063ef0dc13f51424fb00fa170f8bfa38a0f4472656172696573744265617232380121c43b8af831470e9623046871c123f8";
        let bytes: Vec<u8> = (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect();
        assert!(FromServer::decode(channel::PLAYER_STATE, &bytes, 21).is_err());
        let Ok(Some(FromServer::PlayerState(s))) = FromServer::decode(channel::PLAYER_STATE, &bytes, 20) else { panic!() };
        assert_eq!((s.name.as_str(), s.disconnected, s.group.is_some()), ("DreariestBear28", false, true));
    }

    /// Protocol 18 (SVC 2.5.x): its own state channels and categories without translation keys.
    #[test]
    fn reads_protocol_18() {
        let state = unhex("0000ddac4232976849729f03c92cdfdefa780c50726f47616d657231303535010466a790b5ed44409737688e2456ffbd");
        let Ok(Some(FromServer::PlayerState(s))) = FromServer::decode(channel::PLAYER_STATE_V18, &state, 18) else { panic!() };
        assert_eq!(s.name, "ProGamer1055");
        let mut w = Writer::default();
        w.i32(1).raw(&state);
        assert!(matches!(FromServer::decode(channel::PLAYER_STATES_V18, &w.0, 18), Ok(Some(FromServer::PlayerStates(v))) if v.len() == 1));
        let mut w = Writer::default();
        w.utf("music", 16).utf("Music", 16).bool(true).utf("Songs", 256).bool(false);
        let Ok(Some(FromServer::AddCategory(c))) = FromServer::decode(channel::ADD_CATEGORY, &w.0, 18) else { panic!() };
        assert_eq!((c.id.as_str(), c.description.as_deref(), c.name_key), ("music", Some("Songs"), None));
        // Protocol 17 groups have no hidden flag; old servers allow long names.
        let long = "g".repeat(30);
        let mut w = Writer::default();
        w.uuid(&s.uuid).utf(&long, 512).bool(true).bool(false).i16(0);
        let Ok(Some(FromServer::AddGroup(g))) = FromServer::decode(channel::ADD_GROUP, &w.0, 17) else { panic!() };
        assert_eq!((g.name.as_str(), g.has_password, g.hidden), (long.as_str(), true, false));
        // Protocol 17 sounds have no channel id.
        let id = s.uuid;
        for sound in [
            VoicePacket::PlayerSound { channel_id: id, sender: id, data: vec![1, 2, 3], sequence_number: 7, whispering: true, distance: 48.0, category: Some("music".into()) },
            VoicePacket::GroupSound { channel_id: id, sender: id, data: vec![], sequence_number: 8, category: None },
            VoicePacket::LocationSound { channel_id: id, sender: id, location: [1.0, 2.0, 3.0], data: vec![9], sequence_number: 9, distance: 16.0, category: None },
        ] {
            let mut old = sound.encode();
            old.drain(1..17);
            assert_eq!(VoicePacket::decode_v17(&old), Ok(sound));
        }
        assert_eq!(VoicePacket::decode_v17(&[0x8]), Ok(VoicePacket::KeepAlive));
        assert!(VoicePacket::decode_v17(&[0x2, 1]).is_err());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varint_and_utf_match_friendly_byte_buf() {
        let mut w = Writer::default();
        w.varint(300).utf("héllo", 16);
        assert_eq!(&w.0[..2], &[0xAC, 0x02]);
        let mut r = ByteReader::new(&w.0);
        assert_eq!(r.varint(), Ok(300));
        assert_eq!(r.utf(16).as_deref(), Ok("héllo"));
        assert_eq!(ByteReader::new(&w.0[2..]).utf(4), Err(DecodeError));
    }

    #[test]
    fn player_state_round_trips() {
        let s = PlayerState { uuid: Uuid::from_u128(7), name: "Steve".into(), muted: true, force_muted: false, disabled: false, force_disabled: true, disconnected: false, group: Some(Uuid::from_u128(9)) };
        let mut w = Writer::default();
        s.write(&mut w);
        assert_eq!(w.0[0], 0b101001);
        assert_eq!(PlayerState::read(&mut ByteReader::new(&w.0)), Ok(s));
    }

    #[test]
    fn voice_packets_round_trip() {
        for p in [
            VoicePacket::Mic { data: vec![1, 2, 3], sequence_number: 42, whispering: true },
            VoicePacket::PlayerSound { channel_id: Uuid::from_u128(1), sender: Uuid::from_u128(1), data: vec![9; 40], sequence_number: 5, whispering: true, distance: 48.0, category: Some("music".into()) },
            VoicePacket::GroupSound { channel_id: Uuid::from_u128(1), sender: Uuid::from_u128(2), data: vec![], sequence_number: -1, category: None },
            VoicePacket::LocationSound { channel_id: Uuid::from_u128(1), sender: Uuid::from_u128(2), location: [1.5, 64.0, -3.0], data: vec![7], sequence_number: 1, distance: 24.0, category: Some("radio".into()) },
            VoicePacket::ConnectionCheck { nonce: [3; 16] },
            VoicePacket::Ping { id: Uuid::from_u128(3), timestamp: 99 },
        ] {
            assert_eq!(VoicePacket::decode(&p.encode()), Ok(p));
        }
    }

    #[test]
    fn create_group_decodes_and_names_validate() {
        let mut w = Writer::default();
        w.utf("My Group", 24).bool(true).utf("pw", 256).i16(2);
        assert_eq!(
            ToServer::decode(channel::CREATE_GROUP, &w.0),
            Ok(ToServer::CreateGroup { name: "My Group".into(), password: Some("pw".into()), kind: GroupType::Isolated })
        );
        assert!(valid_group_name("My Group"));
        assert!(!valid_group_name(" lead"));
        assert!(!valid_group_name("a\u{7}"));
        assert!(!valid_group_name(&"x".repeat(25)));
        assert!(!valid_group_password(""));
    }

    #[test]
    fn client_reads_what_the_server_sends() {
        let g = ClientGroup { id: Uuid::from_u128(7), name: "Team".into(), has_password: true, persistent: false, hidden: false, kind: GroupType::Isolated };
        let mut s = PlayerState::default_disconnected(Uuid::from_u128(1), "Alex");
        s.group = Some(g.id);
        let states = [s.clone(), PlayerState::default_disconnected(Uuid::from_u128(2), "Sam")];
        for (sent, read) in [
            (ToClient::AddGroup(&g), FromServer::AddGroup(g.clone())),
            (ToClient::RemoveGroup(g.id), FromServer::RemoveGroup(g.id)),
            (ToClient::PlayerState(&s), FromServer::PlayerState(s.clone())),
            (ToClient::PlayerStates(&states), FromServer::PlayerStates(states.to_vec())),
            (ToClient::RemovePlayerState(s.uuid), FromServer::RemovePlayerState(s.uuid)),
            (ToClient::JoinedGroup { group: Some(g.id), wrong_password: false }, FromServer::JoinedGroup { group: Some(g.id), wrong_password: false }),
            (ToClient::JoinedGroup { group: None, wrong_password: true }, FromServer::JoinedGroup { group: None, wrong_password: true }),
        ] {
            assert_eq!(FromServer::decode(sent.channel(), &sent.encode(), COMPATIBILITY_VERSION), Ok(Some(read)));
        }
        assert_eq!(FromServer::decode(channel::PLAYER_STATES, &i32::MAX.to_be_bytes(), COMPATIBILITY_VERSION), Err(DecodeError));
    }

    #[test]
    fn categories_and_sound_flags_match_svc_bytes() {
        let c = VolumeCategory { id: "music".into(), name: "Music".into(), name_key: None, description: Some("Songs".into()), description_key: None, icon: Some(vec![0xFF00_FF00; 256]), parent: Some("radio".into()) };
        let mut w = Writer::default();
        c.write(&mut w);
        // id, name, three optionals, icon flag + 256 ints, parent
        assert_eq!(w.0.len(), 6 + 6 + 1 + (1 + 1 + 5) + 1 + 1 + 1024 + 1 + 6);
        assert_eq!(FromServer::decode(channel::ADD_CATEGORY, &w.0, COMPATIBILITY_VERSION), Ok(Some(FromServer::AddCategory(c.clone()))));
        let mut bad = Writer::default();
        VolumeCategory { id: "Music".into(), ..c }.write(&mut bad);
        assert_eq!(FromServer::decode(channel::ADD_CATEGORY, &bad.0, COMPATIBILITY_VERSION), Err(DecodeError));
        // A group sound with a category: flags 0b10 then the id.
        let p = VoicePacket::GroupSound { channel_id: Uuid::nil(), sender: Uuid::nil(), data: vec![], sequence_number: 0, category: Some("radio".into()) }.encode();
        assert_eq!(&p[p.len() - 7..], &[0b10, 5, b'r', b'a', b'd', b'i', b'o']);
        assert_eq!(category_str(&category_id("radio").unwrap()), "radio");
        assert!(category_id("x y").is_none());
    }

    #[test]
    fn client_side_codecs_mirror_server_side() {
        for p in [
            ToServer::RequestSecret { compatibility_version: COMPATIBILITY_VERSION },
            ToServer::UpdateState { muted: true, disabled: false },
            ToServer::JoinGroup { group: Uuid::from_u128(5), password: Some("pw".into()) },
            ToServer::CreateGroup { name: "G".into(), password: None, kind: GroupType::Open },
            ToServer::LeaveGroup,
        ] {
            assert_eq!(ToServer::decode(p.channel(), &p.encode()), Ok(p));
        }
        let secret = [7u8; 16];
        let pkt = SecretPacket { secret: &secret, connection_id: Uuid::from_u128(1), server_port: 24454, player_uuid: Uuid::from_u128(2), codec: Codec::Audio, mtu_size: 1024, voice_chat_distance: 48.0, keep_alive: 1000, groups_enabled: true, voice_host: "", allow_recording: false };
        let d = InitData::decode(&ToClient::Secret(pkt).encode()).unwrap();
        assert_eq!((d.secret, d.codec, d.server_port, d.keep_alive), (secret, Codec::Audio, 24454, 1000));
        let at = |v: &str| InitData { voice_host: v.into(), ..d.clone() }.voice_address("mc.example");
        assert_eq!(at(""), ("mc.example".into(), 24454));
        assert_eq!(at("25000"), ("mc.example".into(), 25000));
        assert_eq!(at("voice.example:26000"), ("voice.example".into(), 26000));
        assert_eq!(at("voice.example"), ("voice.example".into(), 24454));
        assert_eq!(at("[::1]:27000"), ("::1".into(), 27000));
    }
}
