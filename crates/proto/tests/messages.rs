use neutrino_proto::control::*;
use neutrino_proto::input::*;
use neutrino_proto::stream::{Ctl, VideoHeader};
use neutrino_proto::{parse, Header, WireError, MAX_PACKET};

fn cfg() -> StreamConfig {
    StreamConfig {
        width: 2560,
        height: 1600,
        refresh_hz: 240,
        hide_screen: true,
        mute_host: true,
        max_bitrate: MaxBitrate::Mbps(1000),
        minimize_all: false,
        mic: true,
        camera: false,
    }
}

fn roundtrip<M: Message + PartialEq + core::fmt::Debug>(m: M) {
    let mut buf = [0u8; MAX_PACKET];
    let n = encode(&m, 0xBEEF, 42, &mut buf).unwrap();
    let (h, body) = parse(&buf[..n]).unwrap();
    assert_eq!(
        h,
        Header {
            ty: M::TYPE,
            session: 0xBEEF,
            seq: 42
        }
    );
    assert_eq!(decode::<M>(body).unwrap(), m);

    // Strict: trailing bytes are rejected.
    let mut long = buf[..n].to_vec();
    long.push(0);
    let (_, body) = parse(&long).unwrap();
    assert_eq!(decode::<M>(body), Err(WireError::Invalid("trailing bytes")));
}

#[test]
fn control_messages_roundtrip() {
    roundtrip(Hello {
        request: 7,
        config: cfg(),
    });
    roundtrip(Welcome {
        request: 7,
        config: cfg(),
    });
    roundtrip(Reject {
        reason: RejectReason::BadConfig,
    });
    roundtrip(Ping { client_ts_us: 99 });
    roundtrip(Pong {
        client_ts_us: 1,
        host_rx_us: 2,
        host_tx_us: 3,
    });
    roundtrip(Bye { reason: ByeReason::HostError });
    roundtrip(Setup);
    roundtrip(Hello {
        request: 1,
        config: StreamConfig {
            width: 0,
            height: 0,
            ..cfg()
        },
    });
    let mut samples = [0i16; neutrino_proto::audio::CHUNK_FRAMES * 2];
    samples[0] = -32768;
    samples[479] = 12345;
    let chunk = neutrino_proto::audio::AudioChunk { seq: 9, samples };
    let mut buf = vec![0u8; neutrino_proto::audio::AudioChunk::LEN];
    chunk.write(&mut neutrino_proto::wire::Writer::new(&mut buf)).unwrap();
    assert_eq!(neutrino_proto::audio::AudioChunk::read(&buf).unwrap(), chunk);
}

#[test]
fn header_rejects_bad_version_and_type() {
    let mut buf = [0u8; 16];
    let n = encode(&Bye { reason: ByeReason::Left }, 1, 1, &mut buf).unwrap();
    let mut bad = buf[..n].to_vec();
    bad[0] = 99;
    assert_eq!(parse(&bad).unwrap_err(), WireError::BadVersion(99));
    bad[0] = neutrino_proto::VERSION;
    bad[1] = 200;
    assert_eq!(parse(&bad).unwrap_err(), WireError::UnknownType(200));
    assert_eq!(parse(&buf[..5]).unwrap_err(), WireError::Truncated);
}

#[test]
fn invalid_stream_config_is_rejected() {
    let bad = [
        StreamConfig { width: 0, ..cfg() },
        StreamConfig {
            width: 0,
            height: 2,
            ..cfg()
        },
        StreamConfig {
            height: 1599,
            ..cfg()
        },
        StreamConfig {
            refresh_hz: 0,
            ..cfg()
        },
    ];
    for c in bad {
        let mut buf = [0u8; 64];
        let n = encode(&Welcome { request: 0, config: c }, 1, 1, &mut buf).unwrap();
        let (_, body) = parse(&buf[..n]).unwrap();
        assert!(decode::<Welcome>(body).is_err(), "{c:?} accepted");
    }
    // mute_host (before the 2-byte max bitrate and the three flags after it) is a strict bool.
    let mut buf = [0u8; 64];
    let n = encode(&Welcome { request: 0, config: cfg() }, 1, 1, &mut buf).unwrap();
    buf[n - 6] = 2;
    let (_, body) = parse(&buf[..n]).unwrap();
    assert!(decode::<Welcome>(body).is_err());
}

#[test]
fn input_roundtrip() {
    let events = [
        InputEvent::MouseRel { dx: -3, dy: 7 },
        InputEvent::MouseRel {
            dx: i16::MAX,
            dy: i16::MIN,
        },
        InputEvent::Button {
            button: MouseButton::X2,
            down: true,
        },
        InputEvent::MouseAt { x: 0, y: u16::MAX },
        InputEvent::Wheel { v: -120, h: 30 },
        InputEvent::Locks { caps: true, num: false },
        InputEvent::Key {
            scancode: Scancode::new(0x4B, true),
            down: false,
        },
        InputEvent::Pad {
            index: 3,
            state: PadState {
                buttons: 0x1001,
                left_trigger: 255,
                right_trigger: 1,
                left_x: i16::MIN,
                left_y: i16::MAX,
                right_x: -1,
                right_y: 1,
            },
        },
        InputEvent::PadGone { index: 0 },
    ];
    let mut msg = Vec::new();
    Ctl::write_input(123_456, &events, &mut msg).unwrap();
    let Ctl::Input(batch) = Ctl::read(&msg).unwrap() else {
        panic!("not input")
    };
    assert_eq!(batch.client_ts_us, 123_456);
    assert_eq!(batch.len(), events.len());
    assert_eq!(batch.iter().collect::<Vec<_>>(), events);
}

#[test]
fn input_rejects_garbage() {
    let mut msg = Vec::new();
    Ctl::write_input(0, &[InputEvent::MouseRel { dx: 1, dy: 1 }], &mut msg).unwrap();
    let body = &msg[1..];

    let mut bad_tag = body.to_vec();
    bad_tag[9] = 77;
    assert!(InputBatch::decode(&bad_tag).is_err());

    let mut bad_count = body.to_vec();
    bad_count[8] = 2;
    assert!(InputBatch::decode(&bad_count).is_err());

    let mut trailing = body.to_vec();
    trailing.push(0);
    assert!(InputBatch::decode(&trailing).is_err());

    assert!(Scancode::from_raw(0x1234).is_err());

    Ctl::write_input(0, &[InputEvent::PadGone { index: PADS as u8 }], &mut msg).unwrap();
    assert!(Ctl::read(&msg).is_err());
}

#[test]
fn a_full_batch_of_the_longest_event_fits() {
    let e = InputEvent::Pad {
        index: 0,
        state: PadState::default(),
    };
    let mut msg = Vec::new();
    Ctl::write_input(0, &[e; 255], &mut msg).unwrap();
    assert_eq!(msg.len(), 1 + 9 + 255 * InputEvent::MAX_LEN);
}

#[test]
fn notice_roundtrip() {
    let mut msg = Vec::new();
    Ctl::Notice("no camera – sorry").write(&mut msg);
    assert!(matches!(Ctl::read(&msg), Ok(Ctl::Notice("no camera – sorry"))));
}

#[test]
fn wanted_roundtrip() {
    let mut msg = Vec::new();
    for on in [true, false] {
        Ctl::MicWanted(on).write(&mut msg);
        assert!(matches!(Ctl::read(&msg), Ok(Ctl::MicWanted(v)) if v == on));
        Ctl::CameraWanted(on).write(&mut msg);
        assert!(matches!(Ctl::read(&msg), Ok(Ctl::CameraWanted(v)) if v == on));
    }
}

#[test]
fn keystate_tracks_and_lists() {
    let mut ks = KeyState::default();
    assert!(ks.is_empty());
    let a = Scancode::new(0x1E, false);
    let right_ctrl = Scancode::new(0x1D, true);
    let left_ctrl = Scancode::new(0x1D, false);
    ks.apply(&InputEvent::Key {
        scancode: a,
        down: true,
    });
    ks.apply(&InputEvent::Key {
        scancode: right_ctrl,
        down: true,
    });
    ks.apply(&InputEvent::Button {
        button: MouseButton::Left,
        down: true,
    });
    assert!(ks.key(a) && ks.key(right_ctrl) && !ks.key(left_ctrl));
    assert_eq!(ks.pressed_keys().collect::<Vec<_>>(), vec![a, right_ctrl]);
    assert_eq!(
        ks.pressed_buttons().collect::<Vec<_>>(),
        vec![MouseButton::Left]
    );
    ks.apply(&InputEvent::Key {
        scancode: a,
        down: false,
    });
    ks.apply(&InputEvent::Key {
        scancode: right_ctrl,
        down: false,
    });
    ks.apply(&InputEvent::Button {
        button: MouseButton::Left,
        down: false,
    });
    assert!(ks.is_empty());
}

#[test]
fn mute_only_changes_keep_the_video() {
    let a = cfg();
    assert!(a.same_video(&StreamConfig { mute_host: false, ..a }));
    assert!(a.same_video(&StreamConfig { max_bitrate: MaxBitrate::Dynamic, ..a }));
    for m in [MaxBitrate::Dynamic, MaxBitrate::Mbps(1), MaxBitrate::Mbps(1000), MaxBitrate::Unlimited] {
        assert_eq!(MaxBitrate::from_wire(m.to_wire()), m);
    }
    assert!(!a.same_video(&StreamConfig { refresh_hz: 60, ..a }));
}

#[test]
fn stream_messages_roundtrip() {
    let h = VideoHeader {
        frame_id: 77,
        width: 3360,
        height: 2100,
        idr: true,
        capture_us: 1 << 40,
        encode_start_off_us: 300,
        encode_end_off_us: 2600,
    };
    assert_eq!(VideoHeader::read(&h.write()).unwrap(), h);

    let mut msg = Vec::new();
    Ctl::Clipboard("héllo\nworld").write(&mut msg);
    assert!(matches!(Ctl::read(&msg).unwrap(), Ctl::Clipboard("héllo\nworld")));
    Ctl::DecoderReset.write(&mut msg);
    assert!(matches!(Ctl::read(&msg).unwrap(), Ctl::DecoderReset));
    Ctl::InputInjected { client_ts_us: 5, inject_us: 6 }.write(&mut msg);
    assert!(matches!(Ctl::read(&msg).unwrap(), Ctl::InputInjected { client_ts_us: 5, inject_us: 6 }));
    msg.push(0);
    assert!(Ctl::read(&msg).is_err());
}
