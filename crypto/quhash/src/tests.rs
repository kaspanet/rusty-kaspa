use super::*;
use hex_literal::hex;

fn record(value: u8) -> Hash384 {
    let mut hasher = RecordHasher::new();
    hasher.update([value]);
    hasher.finalize()
}

// Keep the original frame and cursor vectors in bucket zero.
fn events<const N: usize>() -> [Event; N] {
    core::array::from_fn(|i| {
        let digest = record(u8::try_from(i / 2).unwrap());
        if i.is_multiple_of(2) { Event::create(Hash::default(), digest) } else { Event::spend(Hash::default(), digest) }
    })
}

#[test]
fn domains_are_distinct_after_zero_padding() {
    let domains = [RECORD, PAGE, NODE, LINK_FRAME, INIT].map(|label| {
        let mut padded = [0; 16];
        padded[..label.len()].copy_from_slice(label);
        padded
    });
    for (i, domain) in domains.iter().enumerate() {
        assert!(!domains[..i].contains(domain));
    }
}

#[test]
fn record_and_initial_cursor_vectors() {
    assert_eq!(
        record(0),
        Hash384::from_bytes(hex!("bce268472c2e560df72d267dccc0edf0b2fe1818e9e45ced63dabf02284a3213314482de6d18338a85b44ed3a27a23f8"))
    );
    let cursor = Cursor::initial();
    let endpoint =
        Hash384::from_bytes(hex!("9924dd0e4a691feed4349a68409079d9202c0f1577eb429b1067fce29cc853caa9001c28a10656d97ac466b01b8b56ec"));
    assert_eq!(cursor.head_hash, endpoint);
    assert_eq!(cursor.tail_hash, endpoint);
    assert_eq!((cursor.length, cursor.frame_count, cursor.skip, cursor.next_seq), (0, 0, 0, 0));
    assert_eq!(EMPTY_QUHASH, Hash::from_bytes(hex!("0501b8c515611cd123ba16b25872250c2c5d7259b64f7fbd4c669fffce5ed133")));
    assert_eq!(cursor.commitment(), EMPTY_QUHASH);
}

#[test]
fn bucket_histogram_finds_first_nonempty_bucket() {
    let mut histogram = BucketHistogram::default();
    let first = Bucket::from_byte(0);
    let last = Bucket::from_byte(255);
    histogram.increment(first);
    histogram.increment(last);
    assert_eq!(histogram.first_nonempty_bucket(), Some(0));
    assert!(histogram.try_decrement(first));
    assert!(!histogram.try_decrement(first));
    assert_eq!(histogram.first_nonempty_bucket(), Some(127));
    assert!(histogram.try_decrement(last));
    assert_eq!(histogram.first_nonempty_bucket(), None);
    assert!(histogram.is_empty());
}

#[test]
fn event_tag_commits_to_outpoint_prefix_and_kind() {
    let digest = record(0);
    for first in 0..=u8::MAX {
        let mut bytes = [0; 32];
        bytes[0] = first;
        let id = Hash::from_bytes(bytes);
        for (event, kind, sign) in [(Event::create(id, digest), EventKind::Create, 1), (Event::spend(id, digest), EventKind::Spend, 0)]
        {
            assert_eq!(event.kind(), kind);
            assert_eq!(event.bucket().index(), usize::from(first >> 1));
            let mut state = hasher(PAGE);
            state.write_len(1).update(&[(first & 0xfe) | sign]).update(digest.as_bytes());
            assert_eq!(page_hash(&[event]), finalize(&state));
        }
    }
}

#[test]
fn page_hash_matches_explicit_event_encoding() {
    let events = events::<PAGE_SIZE>();
    for len in 1..=PAGE_SIZE {
        let page = &events[..len];
        let mut state = hasher(PAGE);
        state.write_len(len);
        for event in page {
            let sign = match event.kind() {
                EventKind::Create => 1,
                EventKind::Spend => 0,
            };
            state.update(&[sign]).update(event.digest().as_bytes());
        }
        assert_eq!(page_hash(page), finalize(&state), "{len} events");
    }
}

#[test]
fn frame_vectors() {
    let events = events::<257>();
    assert_eq!(frame_root(&[]), None);
    for (len, expected) in [
        (1, hex!("a2864a445addd5b9d6c42741e914c7f7efd3698acccdbf2a10dce70e9c2963ada32b07b24fce18fc5d80f7ba5eb894f8")),
        (64, hex!("209c6fc1adbe8cce1c9faf9d79ca490125ee376fd9f16d209c9892d5c0d913599f798b2420b13ffa148518c57edcfc69")),
        (65, hex!("89db8443baaa3cf9cf9581f01d97535edf7dbf516c1ec6640b855d8e8fd7c87e194e179116930b0b5a77f21451b610a0")),
        // Three pages promote the last page once. Five pages promote it twice.
        (129, hex!("77109de1d7c4d2ec03596c8f896623b46efb9866e4f9e9258d529481c5357c8d6da14d7f5246d843a83912257915b068")),
        (257, hex!("79a2800dde389c25358b5da8cad9483a9700520f9c71e0689744c236b9eb2c3bfaf2c1b29ea892d19a49e57a108b934f")),
    ] {
        assert_eq!(frame_root(&events[..len]), Some(Hash384::from_bytes(expected)), "{len} events");
    }
}

#[test]
fn frame_link_and_cursor_commitment_vectors() {
    let initial = Cursor::initial();
    let events = events::<129>();
    let root = frame_root(&events).unwrap();
    let tail = link_frame(&initial.tail_hash, events.len(), &root);
    assert_ne!(tail, link_frame(&initial.tail_hash, events.len() - 1, &root));
    assert_eq!(
        tail,
        Hash384::from_bytes(hex!("a90c5bccc4b861c5b682c6b8b91fbff51ce2e3170806f388a54127a51a2b97e9653b919659ff71da25b64fbb05c78db8"))
    );

    let full = Cursor { tail_hash: tail, length: 129, frame_count: 1, next_seq: 1, ..initial };
    assert_eq!(full.commitment(), Hash::from_bytes(hex!("dccac8b98888c08cbe9270f976f7ff94761fe768518d135caff21b0628de7711")));

    // The same events split across two mergesets produce two links.
    let first = link_frame(&initial.tail_hash, 64, &frame_root(&events[..64]).unwrap());
    let second = link_frame(&first, 65, &frame_root(&events[64..]).unwrap());
    let split = Cursor { tail_hash: second, frame_count: 2, next_seq: 2, ..full };
    assert_eq!(split.commitment(), Hash::from_bytes(hex!("2ca61b5f8325dd11b54cdb8541d71b588aa0d33d0f0308339ce902ec384839c6")));

    let partial = Cursor { length: 128, skip: 1, ..full };
    assert_eq!(partial.commitment(), Hash::from_bytes(hex!("ab14d764b20f4590e403e73cd80d4df74cf32c62a8574a8ec17a1f2885353615")));
    assert_eq!(partial.commitment(), Cursor { next_seq: 42, ..partial }.commitment());

    let drained = Cursor { head_hash: tail, tail_hash: tail, next_seq: 1, ..initial };
    assert_eq!(drained.commitment(), Hash::from_bytes(hex!("6eb6ec03cd79014eb540b08670b1b21e0dd0c647828eb1b0879082816b313108")));
}

#[test]
fn cursor_appends_and_consumes_frames() {
    let initial = Cursor::initial();
    let mut cursor = initial;
    let events = events::<5>();
    let first = cursor.append_frame(events[..3].to_vec()).unwrap();
    assert_eq!(first.prev_tail(), initial.tail_hash);
    assert_eq!(first.events(), &events[..3]);
    assert_eq!(Some(first.frame_root()), frame_root(&events[..3]));
    let first_tail = link_frame(&initial.tail_hash, 3, &first.frame_root());
    assert_eq!(cursor, Cursor { tail_hash: first_tail, length: 3, frame_count: 1, next_seq: 1, ..initial });

    let second = cursor.append_frame(events[3..].to_vec()).unwrap();
    assert_eq!(second.prev_tail(), first_tail);
    let tail_hash = link_frame(&first_tail, 2, &second.frame_root());
    let full = Cursor { tail_hash, length: 5, frame_count: 2, next_seq: 2, ..initial };
    assert_eq!(cursor, full);

    cursor.consume_head(&first, 1);
    let partial = Cursor { length: 4, skip: 1, ..full };
    assert_eq!(cursor, partial);
    assert!(cursor.append_frame(Vec::new()).is_none());
    assert_eq!(cursor, partial);

    cursor.consume_head(&first, 2);
    assert_eq!(cursor, Cursor { head_hash: first_tail, length: 2, frame_count: 1, ..full });
    cursor.consume_head(&second, 2);
    let drained = Cursor { head_hash: tail_hash, tail_hash, next_seq: 2, ..initial };
    assert_eq!(cursor, drained);

    let next = cursor.append_frame(events[..1].to_vec()).unwrap();
    assert_eq!(next.prev_tail(), drained.tail_hash);
    let tail_hash = link_frame(&drained.tail_hash, 1, &next.frame_root());
    assert_eq!(cursor, Cursor { tail_hash, length: 1, frame_count: 1, next_seq: 3, ..drained });
}

#[cfg(feature = "parallel")]
#[test]
fn frame_root_is_independent_of_worker_count() {
    let events = events::<512>();
    let root = |workers| {
        let pool = rayon::ThreadPoolBuilder::new().num_threads(workers).build().unwrap();
        pool.install(|| frame_root(&events))
    };
    assert_eq!(root(1), root(8));
}
