//! A packet is decoded once for all the streams that stand where the first one stood (`XIAOHU_NATIVE_SOUND_ONCE=1`, off until it is measured).
//!
//! In a busy street the engine has up to 140 streams going, and some play the same thing from its beginning: at the same time, or a moment after one another.
//! What a decoder makes of a packet goes by the packet and by its own state, and by nothing else; and its state goes by the packets it has had since it
//! was new. So two that have had the same packets from their beginnings are the same, and of the next packet both make the same samples and become the
//! same again. Nothing but that is used here, so with the switch on every stream hears what its own decoder would have made, to the last bit:
//!
//! - Where a decoder stands has a number ([`Stand`]). New, or begun anew (`OPUS_RESET_STATE`: "equivalent to a freshly initialized state", `opus_defines.h`),
//!   it is the number of its channels: [`begun`].
//! - The first that is given a packet at a stand gets a number nobody has had for where it stands after it. Every other that is given the same bytes at the
//!   same stand, as long as a place remembers (the last [`PLACES`] such packets), gets the same number: by the two sentences above it is the same decoder.
//! - With the number go the samples and the whole state, if they are kept ([`Kept`]): who comes later takes both and does not decode. ("Only a shallow copy is
//!   sufficient to copy it", `opus.h`.) They are kept only while one packet in seven comes again, for they are 34 KB a place.
//! - After a packet that could not be decoded nobody knows where a decoder stands, until it begins anew.
//!
//! Two threads often have the same packet at the same moment, for the engine gives such streams theirs one after the other. The second one then leaves its
//! order once more behind all others ([`Taken::Soon`]) and takes what the first has made when its turn comes again; it waits for nobody.
//!
//! **Not done:** a stream that begins in the middle of what another plays. Its decoder comes close to the other's as the packets go by, but not to the bit
//! by any number of them that could be named (the filter for a note's pitch feeds on its own output, and a band's loudness is half the last packet's).
//! The log's line "sound:" counts those packets too, so that a run says what they would be worth.
use std::hash::{DefaultHasher, Hasher};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use xiaohu_native_opus::Decoder;

use crate::counts::{Counts, add};
use crate::lock;

pub const SWITCH: &str = "XIAOHU_NATIVE_SOUND_ONCE";
/// Some 70 ms of a busy street. With the state and the samples: 17 MB once it pays.
const PLACES: usize = 512;
/// The longest packet a place has room for: as long as the engine's slot ([`crate::opus`]).
const ROOM: usize = 0x280;
/// After so many packets it is looked again whether it pays.
const LOOKS: u32 = 1024;

/// Where a decoder stands. Two with the same number are the same bit for bit.
pub type Stand = u64;

/// Where a decoder of so many channels stands that is new or was begun anew.
pub fn begun(channels: usize) -> Stand {
    channels as Stand
}
/// (Above every [`begun`].)
const FIRST: Stand = 16;

/// What is known of a packet at a place.
#[derive(Clone, Copy, PartialEq)]
enum How {
    /// A thread decodes it just now.
    InHand,
    /// It was decoded, and its samples and state are kept ([`Kept`]), unless a newer packet's are there by now.
    Kept,
    /// It was decoded.
    Known,
}

#[derive(Clone, Copy)]
struct Place {
    /// Where the decoder stood before the packet, and where it stands after it.
    stood: Stand,
    stands: Stand,
    /// The packet's length. (Nought: nothing here yet.)
    bytes: usize,
    how: How,
}

/// The packets of late, all under one lock that nobody has for long.
struct Late {
    /// For each place a number made of its packet's bytes, to find it by, and the packet itself, [`ROOM`] bytes each.
    numbers: Vec<u64>,
    places: Vec<Place>,
    packets: Vec<u8>,
    next: usize,
    /// The last stand given out.
    last: Stand,
    looks: u32,
    again: u32,
}

/// What a decoder made of a place's packet, and all of it after that. (Each under its own lock, which no thread waits for.)
#[derive(Default)]
struct Kept {
    stands: Stand,
    state: Vec<u8>,
    samples: Vec<f32>,
}

/// A packet that is to be decoded: where it is remembered, and where the decoder stands after it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ticket {
    place: Option<usize>,
    stands: Stand,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Taken {
    /// Not to be decoded: its frames are in the samples, so many, and the decoder is as if it had made them. Where it stands now.
    Had(usize, Stand),
    /// Another thread decodes the same just now: worth coming back for, once.
    Soon,
    /// To be decoded; then [`Once::keep`], or [`Once::leave`] if it could not be.
    Decode(Ticket),
}

pub struct Once {
    pub on: bool,
    pays: AtomicBool,
    late: Mutex<Late>,
    kept: Vec<Mutex<Kept>>,
}

impl Once {
    /// `pays`: as if enough packets had come again already.
    pub fn new(on: bool, pays: bool) -> Once {
        // (Off, it has no memory at all.)
        let places = if on { PLACES } else { 0 };
        let late = Late {
            numbers: vec![0; places],
            places: vec![Place { stood: 0, stands: 0, bytes: 0, how: How::Known }; places],
            packets: vec![0; places * ROOM],
            next: 0,
            last: FIRST,
            looks: 0,
            again: 0,
        };
        Once { on, pays: AtomicBool::new(pays), late: Mutex::new(late), kept: (0..places).map(|_| Mutex::default()).collect() }
    }

    /// A stream's next packet, whose decoder stands at `stood`. `came_back`: it was told [`Taken::Soon`] for this packet before.
    pub fn take(&self, stood: Stand, packet: &[u8], decoder: &mut Decoder, samples: &mut [f32], came_back: bool, counts: &Counts) -> Taken {
        let number = number_of(packet);
        let pays = self.pays.load(Relaxed);
        // (The lock of all is given back before anything long.)
        let (at, stands) = {
            let mut late = lock(&self.late);
            let late = &mut *late;
            if late.places.is_empty() || packet.is_empty() || packet.len() > ROOM {
                late.last += 1;
                return Taken::Decode(Ticket { place: None, stands: late.last });
            }
            // The same bytes at the same stand; and whether they were there at another one.
            let (mut found, mut elsewhere) = (None, false);
            for (at, _) in late.numbers.iter().enumerate().filter(|(_, one)| **one == number) {
                let place = &late.places[at];
                if place.bytes == packet.len() && late.packets[at * ROOM..][..packet.len()] == *packet {
                    if place.stood == stood {
                        found = Some(at);
                        break;
                    }
                    elsewhere = true;
                }
            }
            if !came_back && pays && found.is_some_and(|at| late.places[at].how == How::InHand) {
                return Taken::Soon;
            }
            late.looks += 1;
            late.again += u32::from(found.is_some());
            if late.looks == LOOKS {
                self.pays.store(late.again * 7 >= LOOKS, Relaxed);
                (late.looks, late.again) = (0, 0);
            }
            add(&counts.again, u64::from(found.is_some()));
            add(&counts.elsewhere, u64::from(found.is_none() && elsewhere));
            let Some(at) = found else {
                let at = late.next;
                late.next = (at + 1) % PLACES;
                late.last += 1;
                late.numbers[at] = number;
                late.places[at] = Place { stood, stands: late.last, bytes: packet.len(), how: How::InHand };
                late.packets[at * ROOM..][..packet.len()].copy_from_slice(packet);
                return Taken::Decode(Ticket { place: Some(at), stands: late.last });
            };
            let Place { stands, how, .. } = late.places[at];
            if how != How::Kept {
                // (What was decoded while it did not pay is this thread's to keep now.)
                if pays && how == How::Known {
                    late.places[at].how = How::InHand;
                }
                return Taken::Decode(Ticket { place: Some(at), stands });
            }
            (at, stands)
        };
        let ticket = Ticket { place: Some(at), stands };
        let Ok(kept) = self.kept[at].try_lock() else {
            return Taken::Decode(ticket);
        };
        if kept.stands != stands || kept.samples.len() > samples.len() || !decoder.go_on_from(&kept.state) {
            return Taken::Decode(ticket);
        }
        samples[..kept.samples.len()].copy_from_slice(&kept.samples);
        add(&counts.spared, 1);
        Taken::Had(kept.samples.len() / decoder.channels().max(1), stands)
    }

    /// `decoder` has just made `samples` (all of them) of the packet `ticket` is for: where it stands now.
    pub fn keep(&self, ticket: Ticket, decoder: &Decoder, samples: &[f32]) -> Stand {
        let Some(at) = ticket.place else {
            return ticket.stands;
        };
        let mut is_kept = false;
        if self.pays.load(Relaxed)
            && let Ok(mut kept) = self.kept[at].try_lock()
        {
            // (Another thread that decoded the same may have been first.)
            if kept.stands != ticket.stands {
                kept.stands = ticket.stands;
                kept.state.clear();
                kept.state.extend_from_slice(decoder.state());
                kept.samples.clear();
                kept.samples.extend_from_slice(samples);
            }
            is_kept = true;
        }
        self.done(ticket, if is_kept { How::Kept } else { How::Known });
        ticket.stands
    }

    /// The packet `ticket` is for could not be decoded: nobody is at it any more.
    pub fn leave(&self, ticket: Ticket) {
        self.done(ticket, How::Known);
    }

    fn done(&self, ticket: Ticket, how: How) {
        let Some(at) = ticket.place else {
            return;
        };
        let mut late = lock(&self.late);
        // (The place may be another packet's by now.)
        if let Some(place) = late.places.get_mut(at)
            && place.stands == ticket.stands
        {
            place.how = how;
        }
    }
}

/// A number to find a packet by. (Whether it is the same packet its bytes say.)
fn number_of(packet: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    hasher.write(packet);
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opus::testing::packets;

    fn decoder() -> Decoder {
        Decoder::new(48_000, 2).unwrap()
    }
    fn of(count: &std::sync::atomic::AtomicU64) -> u64 {
        count.load(Relaxed)
    }

    #[test]
    fn who_stands_where_another_stood_takes_what_that_one_made_of_the_packet() {
        let (once, counts, packets) = (Once::new(true, true), Counts::default(), packets(8, 2, 4));
        let (mut first, mut second, mut alone) = (decoder(), decoder(), decoder());
        let (mut a, mut b, mut c) = (vec![0.0f32; 1920], vec![0.0f32; 1920], vec![0.0f32; 1920]);
        let (mut stood, mut stood_second) = (begun(2), begun(2));
        for (n, packet) in packets.iter().enumerate() {
            let packet = &packet[2..];
            let Taken::Decode(ticket) = once.take(stood, packet, &mut first, &mut a, false, &counts) else {
                panic!("nobody had packet {n}");
            };
            // While the first is at it the second is told to come back; when it does, and the first is still at it, it decodes for itself.
            assert_eq!(once.take(stood_second, packet, &mut second, &mut b, false, &counts), Taken::Soon);
            if n == 3 {
                assert_eq!(once.take(stood_second, packet, &mut second, &mut b, true, &counts), Taken::Decode(ticket));
                assert_eq!(second.decode(packet, 960, &mut b), Ok(960));
                assert_eq!(once.keep(ticket, &second, &b), ticket.stands);
            }
            assert_eq!(first.decode(packet, 960, &mut a), Ok(960));
            stood = once.keep(ticket, &first, &a);
            if n != 3 {
                assert_eq!(once.take(stood_second, packet, &mut second, &mut b, true, &counts), Taken::Had(960, stood));
            }
            stood_second = stood;
            // Both are what a decoder makes that knows of nobody.
            assert_eq!(alone.decode(packet, 960, &mut c), Ok(960));
            assert!(a == c && b == c && first.state() == alone.state() && second.state() == alone.state(), "packet {n}");
        }
        assert!(stood > FIRST && begun(2) < FIRST);
        assert_eq!((of(&counts.again), of(&counts.spared), of(&counts.elsewhere)), (8, 7, 0));
    }

    #[test]
    fn a_stream_that_begins_in_the_middle_of_anothers_is_decoded_by_itself() {
        let (once, counts, packets) = (Once::new(true, true), Counts::default(), packets(6, 2, 5));
        let (mut first, mut late) = (decoder(), decoder());
        let mut samples = vec![0.0f32; 1920];
        let mut go = |decoder: &mut Decoder, stood: Stand, packet: &[u8]| match once.take(stood, &packet[2..], decoder, &mut samples, false, &counts) {
            Taken::Decode(ticket) => {
                assert_eq!(decoder.decode(&packet[2..], 960, &mut samples), Ok(960));
                (false, once.keep(ticket, decoder, &samples))
            }
            Taken::Had(960, stands) => (true, stands),
            other => panic!("{other:?}"),
        };
        let mut stood = begun(2);
        for packet in &packets {
            stood = go(&mut first, stood, packet).1;
        }
        // The same bytes, but its decoder is new where the first one's had three packets behind it.
        let mut stood = begun(2);
        for packet in &packets[3..] {
            let (had, stands) = go(&mut late, stood, packet);
            assert!(!had);
            stood = stands;
        }
        assert_eq!((of(&counts.again), of(&counts.spared), of(&counts.elsewhere)), (0, 0, 3));
        // One that begins where the first began goes its whole way after it, and one of another number of channels does not.
        let (mut third, mut stood) = (decoder(), begun(2));
        for packet in &packets {
            let (had, stands) = go(&mut third, stood, packet);
            assert!(had);
            stood = stands;
        }
        assert!(third.state() == first.state());
        assert!(!go(&mut Decoder::new(48_000, 1).unwrap(), begun(1), &packets[0]).0);
    }

    #[test]
    fn nothing_is_kept_until_one_packet_in_seven_comes_again() {
        let (once, counts) = (Once::new(true, false), Counts::default());
        let (mut first, mut second) = (decoder(), decoder());
        let mut samples = vec![0.0f32; 1920];
        // (Nothing is decoded here: what is kept is the decoders as they are.)
        let mut packet_of = {
            let mut n = 0u32;
            move || {
                n += 1;
                [0xFCu8].into_iter().chain(n.to_le_bytes()).collect::<Vec<u8>>()
            }
        };
        // Every packet twice, and still nothing is kept, for until now nobody knew that it would be.
        for n in 0..LOOKS / 2 {
            let packet = packet_of();
            let Taken::Decode(ticket) = once.take(begun(2), &packet, &mut first, &mut samples, false, &counts) else { panic!() };
            once.keep(ticket, &first, &samples);
            assert!(once.kept.iter().all(|kept| lock(kept).state.is_empty()), "{n}");
            assert_eq!(once.take(begun(2), &packet, &mut second, &mut samples, false, &counts), Taken::Decode(ticket));
            once.keep(ticket, &second, &samples);
        }
        assert_eq!((of(&counts.again), of(&counts.spared)), (u64::from(LOOKS / 2), 0));
        // From here on it is.
        let packet = packet_of();
        let Taken::Decode(ticket) = once.take(begun(2), &packet, &mut first, &mut samples, false, &counts) else { panic!() };
        assert_eq!(once.take(begun(2), &packet, &mut second, &mut samples, false, &counts), Taken::Soon);
        once.keep(ticket, &first, &samples);
        assert_eq!(once.take(begun(2), &packet, &mut second, &mut samples, true, &counts), Taken::Had(960, ticket.stands));
        // One that was decoded while nothing was kept is kept by the next that has it; one that could not be decoded has nobody at it.
        let (old, bad) = ([0xFCu8, 2, 0, 0, 0], packet_of());
        let Taken::Decode(ticket) = once.take(begun(2), &old, &mut first, &mut samples, false, &counts) else { panic!() };
        assert_eq!(once.take(begun(2), &old, &mut second, &mut samples, false, &counts), Taken::Soon);
        once.keep(ticket, &first, &samples);
        assert_eq!(once.take(begun(2), &old, &mut second, &mut samples, false, &counts), Taken::Had(960, ticket.stands));
        let Taken::Decode(ticket) = once.take(begun(2), &bad, &mut first, &mut samples, false, &counts) else { panic!() };
        once.leave(ticket);
        assert_eq!(once.take(begun(2), &bad, &mut second, &mut samples, false, &counts), Taken::Decode(ticket));
        // And when packets stop coming again, nothing more is kept.
        for _ in 0..LOOKS {
            let Taken::Decode(ticket) = once.take(begun(2), &packet_of(), &mut first, &mut samples, false, &counts) else { panic!() };
            once.keep(ticket, &first, &samples);
        }
        let packet = packet_of();
        let Taken::Decode(ticket) = once.take(begun(2), &packet, &mut first, &mut samples, false, &counts) else { panic!() };
        once.keep(ticket, &first, &samples);
        assert_eq!(once.take(begun(2), &packet, &mut second, &mut samples, false, &counts), Taken::Decode(ticket));
    }

    #[test]
    fn off_it_has_no_memory_and_a_packet_too_long_for_a_place_is_nobodys() {
        let (off, on, counts) = (Once::new(false, false), Once::new(true, true), Counts::default());
        assert!(off.kept.is_empty() && lock(&off.late).packets.is_empty());
        let (mut one, mut samples) = (decoder(), vec![0.0f32; 1920]);
        for (once, packet) in [(&off, vec![0xFC, 1]), (&on, vec![0xFC; ROOM + 1]), (&on, vec![])] {
            let Taken::Decode(first) = once.take(begun(2), &packet, &mut one, &mut samples, false, &counts) else { panic!() };
            assert_eq!(once.keep(first, &one, &samples), first.stands);
            let Taken::Decode(second) = once.take(begun(2), &packet, &mut one, &mut samples, false, &counts) else { panic!() };
            assert!(first.place.is_none() && second.stands != first.stands);
        }
    }

    #[test]
    fn once_switch_is_off_by_default() {
        if std::env::var_os(SWITCH).is_none() {
            assert!(!xiaohu_native_core::switch::on(SWITCH));
        }
    }

    #[test]
    fn twin_streams_that_diverge_decode_independently_and_stay_bit_exact() {
        let (once, counts) = (Once::new(true, true), Counts::default());
        let (head, tail_a, tail_b) = (packets(3, 2, 11), packets(3, 2, 17), packets(3, 2, 29));
        let (mut a, mut b, mut alone_a, mut alone_b) = (decoder(), decoder(), decoder(), decoder());
        let (mut out_a, mut out_b, mut ref_a, mut ref_b) = (vec![0.0f32; 1920], vec![0.0f32; 1920], vec![0.0f32; 1920], vec![0.0f32; 1920]);
        let (mut stood_a, mut stood_b) = (begun(2), begun(2));
        for pkt in &head {
            let pkt = &pkt[2..];
            let Taken::Decode(t) = once.take(stood_a, pkt, &mut a, &mut out_a, false, &counts) else { panic!() };
            assert_eq!(a.decode(pkt, 960, &mut out_a), Ok(960));
            stood_a = once.keep(t, &a, &out_a);
            assert_eq!(once.take(stood_b, pkt, &mut b, &mut out_b, false, &counts), Taken::Had(960, stood_a));
            stood_b = stood_a;
            assert_eq!(alone_a.decode(pkt, 960, &mut ref_a), Ok(960));
            assert_eq!(alone_b.decode(pkt, 960, &mut ref_b), Ok(960));
        }
        assert_eq!(stood_a, stood_b);
        for (pa, pb) in tail_a.iter().zip(&tail_b) {
            let (pa, pb) = (&pa[2..], &pb[2..]);
            assert_ne!(pa, pb);
            let Taken::Decode(ta) = once.take(stood_a, pa, &mut a, &mut out_a, false, &counts) else { panic!() };
            assert_eq!(a.decode(pa, 960, &mut out_a), Ok(960));
            stood_a = once.keep(ta, &a, &out_a);
            let Taken::Decode(tb) = once.take(stood_b, pb, &mut b, &mut out_b, false, &counts) else { panic!() };
            assert_eq!(b.decode(pb, 960, &mut out_b), Ok(960));
            stood_b = once.keep(tb, &b, &out_b);
            assert_ne!(stood_a, stood_b);
            assert_eq!(alone_a.decode(pa, 960, &mut ref_a), Ok(960));
            assert_eq!(alone_b.decode(pb, 960, &mut ref_b), Ok(960));
            assert!(out_a == ref_a && out_b == ref_b && a.state() == alone_a.state() && b.state() == alone_b.state());
        }
        // Same stand and same packet length, different bytes: must never falsely hit.
        let (p1, p2) = ([0xFCu8, 1, 2, 3], [0xFCu8, 1, 2, 4]);
        let Taken::Decode(t1) = once.take(begun(2), &p1, &mut a, &mut out_a, false, &counts) else { panic!() };
        once.keep(t1, &a, &out_a);
        let Taken::Decode(t2) = once.take(begun(2), &p2, &mut b, &mut out_b, false, &counts) else { panic!() };
        assert_ne!(t1.stands, t2.stands);
    }

    #[test]
    fn evicted_place_ticket_does_not_clobber_new_owner_or_serve_stale_kept() {
        let (once, counts) = (Once::new(true, true), Counts::default());
        let (mut dec, mut other, mut samples) = (decoder(), decoder(), vec![0.0f32; 1920]);
        let make = |n: u32| [0xFCu8].into_iter().chain(n.to_le_bytes()).collect::<Vec<u8>>();
        let first_pkt = make(0);
        let Taken::Decode(stale) = once.take(begun(2), &first_pkt, &mut dec, &mut samples, false, &counts) else {
            panic!("first packet should be decoded");
        };
        assert_eq!(stale.place, Some(0));
        // Wrap the ring completely so slot 0 belongs to a newer packet.
        let mut fresh = stale;
        let last_pkt = make(PLACES as u32);
        for n in 1..=PLACES as u32 {
            let pkt = make(n);
            let Taken::Decode(ticket) = once.take(begun(2), &pkt, &mut dec, &mut samples, false, &counts) else {
                panic!("unique packet {n} should be decoded");
            };
            once.keep(ticket, &dec, &samples);
            fresh = ticket;
        }
        assert_eq!(fresh.place, Some(0));
        assert_ne!(fresh.stands, stale.stands);
        // Late `leave` for the evicted ticket must not disturb the new occupant of slot 0.
        once.leave(stale);
        assert_eq!(once.take(begun(2), &last_pkt, &mut other, &mut samples, false, &counts), Taken::Had(960, fresh.stands));
        // Asking for the evicted packet again must decode anew, never reuse slot 0's `Kept`.
        let Taken::Decode(reborn) = once.take(begun(2), &first_pkt, &mut other, &mut samples, false, &counts) else {
            panic!("evicted packet must not hit");
        };
        assert!(reborn.stands != stale.stands && reborn.stands != fresh.stands);
        // Even a late `keep` for the stale ticket cannot serve wrong bytes to `fresh`: `kept.stands != fresh.stands` falls back to Decode.
        once.keep(stale, &dec, &samples);
        assert_eq!(once.take(begun(2), &last_pkt, &mut other, &mut samples, false, &counts), Taken::Decode(fresh));
    }

    #[test]
    fn short_sample_buffer_falls_back_to_decode_without_sparing() {
        let (once, counts) = (Once::new(true, true), Counts::default());
        let (mut first, mut second) = (decoder(), decoder());
        let (mut full, mut short) = (vec![0.0f32; 1920], vec![0.0f32; 100]);
        let pkt = [0xFCu8, 9, 8, 7];
        let Taken::Decode(ticket) = once.take(begun(2), &pkt, &mut first, &mut full, false, &counts) else { panic!() };
        once.keep(ticket, &first, &full);
        assert_eq!(once.take(begun(2), &pkt, &mut second, &mut short, false, &counts), Taken::Decode(ticket));
        assert_eq!(of(&counts.spared), 0);
    }
}
