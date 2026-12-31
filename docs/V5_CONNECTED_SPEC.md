# V5 connected mode specification (link version 1)

Status: validated 2026-12-17, implementation in progress. Values written
[P] are provisional and are set by measurement at the step named with them.

Connected mode is a half-duplex, acknowledged link between two stations over
FM (simplex or through a voice repeater). It carries a byte stream in each
direction for a host program (Winlink). It reuses the physical layer of
`docs/V5_FRAME_SPEC.md` (called FRAME below), which stays the reference for
everything not redefined here. The broadcast mode of FRAME is unchanged.

## 1. Principles
- Short robust frames set the session up, report, and carry small texts.
- A large object goes in one burst, in the fastest profile the receiver can
  decode, with just enough RaptorQ repair. Missing packets are replaced by
  new ones in a later burst; nothing received is ever wasted.
- The receiver chooses the profile and the sender's level: only it measures
  what arrives.
- Throughput is judged on the whole session, connect to disconnect.

## 2. Profiles
- Objects are sent in LDPC 3/4 profiles only: the RaptorQ symbol is 216
  bytes, one per codeword, in every one of them, so packets received in
  different profiles add up.
- FM transfer set, 13 profiles: HIGH4, HIGH8, HIGH, HIGH+, HIGH++; TURBO4,
  TURBO8, TURBO+, TURBO++; INSANE4, INSANE8, INSANE+, INSANE++.
- HIGH4, TURBO4 and INSANE4 are new rows of the FM table (FRAME section 2),
  added there together with their code:

| idx | name    | const | LDPC | Rs (Bd) | sps | beta | pilots d/p | centre Hz | N | net bit/s, no META |
|-----|---------|-------|------|---------|-----|------|------------|-----------|---|--------------------|
| 21  | HIGH4   | QPSK  | 3/4  | 2000    | 24  | 0.20 | 32/2       | 1500      | 6 | 2775 |
| 22  | TURBO4  | QPSK  | 3/4  | 2400    | 20  | 0.20 | 32/2       | 1740      | 7 | 3338 |
| 23  | INSANE4 | QPSK  | 3/4  | 2666.67 | 18  | 0.20 | 32/2       | 1900      | 8 | 3716 |

- Below HIGH4, objects go as slices in L frames (section 6.3).

## 3. Transmission
[OPENING][LEAD-IN][S frame][GAP][elements]
- Every transmission starts with one S frame, which says what follows.
- Elements: nothing, a probe, L frames, or one superframe burst.
- GAP = 20 ms of silence between two elements of different kinds.
  Consecutive L frames follow each other without gap.
- LEAD-IN: QPSK symbols of the PN sequence (0xF0, 0x1EAD) at 1500 Bd,
  centre 1400 Hz. Its length belongs to the sender and adapts (section 8).
- OPENING: only to open a repeater (section 8), nothing otherwise. QPSK
  symbols of the PN sequence (0xF0, 0x09E4), same rate and centre as the
  lead-in, not part of the length given for it.
- No EOT: the S frame gives the length and the last superframe has LAST_SF.
- A transmission never exceeds the smaller MAX_KEYDOWN of the two stations
  (station setting, default 30 s).

## 4. Short frames
QPSK, LDPC 1/2, 1500 Bd (sps 32), beta 0.20, centre 1400 Hz (occupied band
500-2300 Hz).

| frame | LDPC N | bytes | sync | data | pilots | symbols | duration |
|-------|--------|-------|------|------|--------|---------|----------|
| S     | 576    | 36    | 64   | 288  | 18     | 370     | 0.247 s  |
| L     | 2304   | 144   | 64   | 1152 | 72     | 1288    | 0.859 s  |

- Layout: 64 sync symbols, then groups of 32 data symbols and 2 pilots. No
  group padding.
- Known symbols: the PN of FRAME section 5, tag 0, with profile_index 0xF0
  (S) or 0xF1 (L): outputs 0..63 are the sync, pilot k is output 64 + k.
  profile_index 0xF0..0xFF are never data profiles. Radius 1.
- LDPC N = 576: the IEEE 802.16e rate 1/2 base matrix with z = 24, shifts
  floor(p * 24 / 96).
- Coding chain of FRAME section 7: scrambler, LDPC, interleaver, mapper.
- The last 2 bytes are a CRC-16/CCITT-FALSE over the preceding ones.
  Multi-byte fields are big-endian. Reserved bytes are 0 and ignored.
- Detection: correlation with the known symbols, threshold relative to the
  sidelobe statistics (FRAME section 8). FM carrier policy.

### 4.1 Byte 0 and frame types
Byte 0 = link version (high 4 bits, 1) | type (low 4 bits). A frame of
another version is ignored and reported to the operator.

| type | name     | frame | use |
|------|----------|-------|-----|
| 1    | CONNECT  | S | call |
| 2    | ACCEPT   | S | answer to a call |
| 3    | LINK     | S | every in-session transmission |
| 4    | DISC     | S | end of session |
| 5    | DISC_ACK | S | answer to DISC |
| 6    | IDENT    | S | station identification |
| 8    | TEXT     | L | small object |
| 9    | SLICE    | L | half a RaptorQ packet |

Bytes 1-2 are always the session tag: random, drawn by the caller for each
call, never 0. A frame of another tag is ignored in a session.

Callsign field, 6 bytes: up to 9 characters, base 40, first character most
significant, padded with 0. Alphabet: 0 = end, 1-26 = A-Z, 27-36 = 0-9,
37 = '-', 38 = '/', 39 not used.

### 4.2 CONNECT and ACCEPT
| bytes | CONNECT | ACCEPT |
|-------|---------|--------|
| 3-8   | caller | caller |
| 9-14  | called | called |
| 15    | highest symbol rate: 0 = 2000, 1 = 2400, 2 = 2666.67 Bd | same |
| 16    | MAX_KEYDOWN (s) | same |
| 17    | lead-in of this transmission (10 ms) | same |
| 18    | probe segments that follow | same |
| 19    | attempt, from 0 | 0 |
| 20-26 | REPORT on the last ACCEPT, meaningless in round 0 | REPORT on the CONNECT |
| 27    | round: probes repeated so far (section 8) | 0 |
| 28-33 | 0 | 0 |

### 4.3 LINK
| bytes | field |
|-------|-------|
| 3     | tx_seq: +1 for each new transmission of this station, kept by a repeat |
| 4     | ack_seq: tx_seq of the last transmission received |
| 5     | flags: bit0 POLL, bit1 MORE (more data waiting), bit2 FOLLOWS (the elements described follow) |
| 6-12  | REPORT |
| 13-33 | DESCRIPTOR |

REPORT:

| byte | field |
|------|-------|
| 0    | object id received last |
| 1-2  | need: 0 = complete; burst or slices: RaptorQ packets still wanted; texts: bit map of the missing frames; 0xFFFF = object unknown; burst or slices, 0x8000 + n = n packets held of an object of unknown size (section 7, lost S frame) |
| 3    | profile wanted: profile_index, or 0xF1 for slices |
| 4    | MER expected in the band of the profile wanted, from the last signals measured, 0.25 dB steps, 0xFF = none |
| 5    | level change wanted, signed, 0.5 dB steps |
| 6    | lead-in heard ahead of the last S frame, 10 ms steps, 0xFF = not measured, or only elements were heard since |

DESCRIPTOR: byte 13 is the kind.

| kind | bytes 14-33 |
|------|-------------|
| 0 none    | 0 |
| 1 INLINE  | object id, length, up to 18 bytes of data |
| 2 TEXTS   | object id, number of TEXT frames that follow (the total is in each of them) |
| 3 BURST   | object id, profile_index, codewords (2), first ESI (3), object size (3), object CRC-32 (4) |
| 4 SLICES  | object id, SLICE frames, 0 (2), first slice (3), object size (3), object CRC-32 (4) |

### 4.4 Others
- DISC: sender's callsign (3-8), reason (9: 0 normal, 1 operator abort,
  2 link failure, 3 the sender overmodulates at its lowest level). DISC_ACK: sender's callsign (3-8).
- IDENT: sender's callsign (3-8). Sent before the LINK frame of the first
  transmission that starts more than 5 min [P] after the station last sent
  its callsign.
- TEXT: object id (3), index (4), count (5), length (6), data (7-141, at
  most 135 bytes).
- SLICE: object id (3), slice index s (4-7), data (8-115), 0 (116-141).
  Slice s is the first (s even) or second (s odd) 108 bytes of the packet of
  ESI s / 2. Net rate 1006 bit/s.

## 5. Superframe burst
Superframes of FRAME section 4, with these differences:
- CTRL: fmt_version = 6, so a broadcast receiver rejects it and a connected
  receiver ignores broadcast superframes. session_id = session tag. The
  first byte of sf_counter is the object id, the second the superframe
  index. The reserved byte is the number of codewords of this superframe.
  META and EOT are never set.
- No META codeword.
- Superframes carry N codewords, except the last one, which carries what is
  left and ends after its last codeword.
- N_MIN = 4 [P, step 3, per profile] is the fewest codewords a superframe
  may carry: below that the equaliser has too few known symbols. If fewer
  than N_MIN are left after the full superframes, they join the last full
  one, which then carries up to N + N_MIN - 1. A burst of fewer than N_MIN
  codewords is filled with further repair packets.
- CTRL and PN seeds are unchanged. The pilot sequence simply continues in a
  longer superframe. The detection template is that of FRAME, cut to the
  superframe's length when it is shorter.

## 6. Objects
The byte stream of each direction is cut into objects, numbered from 0
modulo 256 and delivered in order. One object is open at a time per
direction. The sender uses the form with the shortest airtime.

### 6.1 Inline and texts
- INLINE: at most 18 bytes. Covered by the CRC-16 of its S frame.
- TEXTS: at most 16 frames. Missing frames are sent again as they are.

### 6.2 Bursts
- RaptorQ over the object (FRAME section 7 packets, T = 216, K >= 4). The
  object carries no envelope and no AppHeader: size and CRC-32 are in the
  DESCRIPTOR.
- OBJECT_MAX = 65535 bytes [P, step 5].
- First burst: K packets plus repair, at least 2 packets: 5 % of K when the
  MER is 2 dB [P] or more above the profile's threshold, else 10 %.
- Next bursts: the packets needed plus the same repair rule, at new ESIs.
  No ESI is ever sent twice.
- A burst longer than MAX_KEYDOWN is cut; the receiver then reports what it
  still needs.
- The receiver delivers an object only when it decoded and its CRC-32
  matches. A mismatch drops every packet of the object and reports 0xFFFF.

### 6.3 Slices
Used when the receiver wants 0xF1. Slices of a packet already received in
full are ignored. Packets from bursts and from slices add up.

## 7. Link procedure
- The caller runs the link. The called station transmits only to answer: it
  never starts, never polls and never repeats by itself.
- The called station answers a CONNECT, a DISC, and a LINK that has POLL or
  whose DESCRIPTOR is not `none`. The answer is a LINK with the REPORT and,
  in the same transmission, its own data if it has any.
- The caller acknowledges data in the same way. It sends its own data as soon
  as the channel is its own. It polls at once when the called station has
  more to send (MORE, or an object still incomplete).
- Held answer: a station that has just completed an object, or the called
  station on the first LINK of the session, waits up to 0.5 s [P] for data of
  its host, so that they go with the answer.
- Idle: with nothing to send on either side, the caller polls after 1 s, then
  2, 4, 8 and every 10 s [P]. Data in either direction start this over. The
  caller waits for a free channel first.
- Only the caller waits for answers with a timer: the turnaround of the peer
  plus the lead-in (600 ms, more if a longer one was heard, 200 ms more for
  each try without an answer but the first, 1.5 s at most) and an S frame. The turnaround is the longest of the last 8
  measured, 2.5 s [P] before the first one, plus 0.3 s.
- No answer: the caller repeats its LINK with POLL, the same tx_seq, the same
  DESCRIPTOR and without FOLLOWS. It never repeats a burst blindly. After 8
  [P] repeats without an answer the session ends with `link failure`.
- The called station ends the session with `link failure` after 30 s [P]
  without hearing the caller, or after 20 s [P] if it has asked for the end.
  The time counts from the end of what was heard, of what an S frame
  announced, or of its own answer.
- Idle limit: the caller ends the session, reason normal, instead of the
  poll due after 10 [P] polls without data either way, about 100 s after the
  last data.
- Lost S frame: a station that expects nothing looks for the elements it
  would have been told of, in the form it asked for last. Superframes are
  found one by one with the template of their first N_MIN codewords, and
  taken if their CTRL has the session tag; L frames say what they are. The
  packets are kept, and the station does not key while more may follow.
  - The superframe with LAST_SF gives it the turn: it answers at once, as if
    the burst had been announced. If it knows the size of the object it
    reports what it still needs, else the number of packets it holds.
  - If the end was not heard, or after L frames, the caller answers in the
    same way when its timer ends; the called station waits for the poll,
    whose DESCRIPTOR gives the size.
  - In this answer an object of its own, already sent, is only described
    again, without FOLLOWS: the report on it was in the S frame lost.
  - The sender of the burst takes a number of packets held from what the
    object needs. If nothing is missing, it sends the DESCRIPTOR alone.
  - The timer of the caller leaves time to find a first element.
- A sender told 10 times in a row [P] that nothing more of its object arrived
  ends the session, reason link failure.
- A LINK whose tx_seq was already received is answered again, and its data
  are not delivered twice.
- A station never keys while it hears a frame addressed to its session.
- Connect: the caller waits for a free channel, sends CONNECT up to 5 [P]
  times, each wait longer by 0 to 2 s [P] drawn from the tag and the attempt
  so that two stations calling each other do not stay in step, and the called station answers each one. The first LINK of the caller
  has POLL. The session is up for the called station when it receives it.
- Disconnect: after the stream is empty. The caller sends DISC up to 3 times;
  the called station sends it as an answer to a poll.

## 8. Link measurement
- Probe, after CONNECT and ACCEPT: 5 segments of 400 symbols of the PN QPSK
  (0xF2, 0) at 2666.67 Bd, beta 0.20, centre 1900 Hz (300-3500 Hz), 0.75 s
  in all. Segment levels relative to the station's present level: -9, -6,
  -3, 0, +3 dB, limited to 0 dBFS peak.
- The receiver measures, per segment, the MER in the band of each symbol
  rate. The best segment gives the level change, the MERs there give the
  first profile. A change of level, up or down, is asked for if it gains 1 dB
  of MER or more. A MER more than 8 dB [P] over the threshold of the fastest
  profile the two stations can use counts as 8 dB: beyond, nothing is gained.
  Among levels as good, within 0.5 dB, the nearest to the present one is
  asked for. Within a probe a rise is at most +3 dB.
- The level of a station stays within -25 and 0 dBFS. Every session starts at
  the station setting: the level found by the last one says nothing of
  another path, such as a repeater after a direct link. From -12 dBFS down the operator is told to lower the audio into the
  radio.
- Too loud down to the lowest segment: the MER there is under 19 dB [P] and
  within 1 dB of the best segment (noise would make it the worst one). The
  receiver then asks for -12 dB, below what the probe covers, and the probe
  is done again: the caller sends a new CONNECT with the next round number,
  and the REPORT on the ACCEPT. This goes on until neither station asks for
  less than -9 dB or more than +3 dB, 4 rounds [P] at most. The called
  station follows the REPORT of a round once.
- Too weak up to the highest segment: the fastest profile has less than 4 dB
  [P] over its threshold there, and the last 3 dB step still gains 2 dB [P]
  or more (distortion, or a station at 0 dBFS, gives less). The receiver asks
  for +6 dB, above what the probe covers, and the probe is done again in the
  same way. If such a round, asked for by weakness alone, gets no answer
  after 2 [P] CONNECTs, the caller goes on with its first LINK: the stations
  have heard each other already.
- A station asked for this although its last probe reached -25 dBFS sends
  DISC, reason 3, instead: the call ends and both operators are told whose
  audio is too loud.
- In session the MER of each burst updates both. Only a probe measures
  the other levels, a burst gives an estimate of them:
  - after a burst that did not fail, or an L or S frame while slices are
    wanted, no lower level is asked for;
  - after a burst that failed, one lower by 3 dB [P] at most. If the MER of
    the next burst is no better, or was not measured, the receiver asks for
    the level before again, and for no lower one until the next probe.
- The profile wanted is the
  fastest one whose threshold plus margin is met; thresholds and margins are
  a table set at step 3, the rule is judged at step 5.
- A burst fails, whatever the MER, if it decodes less than half of its
  codewords, or if it loses 3 [P] or more and the next profile down, at the
  MER expected, would have carried more in the same time (net rate times the
  share decoded). "Down" is a lower net rate and a threshold no higher. When
  the S frame was lost, superframes never heard count only if less than half
  of the burst was decoded: its start may have been cut.
- After a failure only profiles down from the one that failed are wanted,
  until one of these:
  - the MER expected in its band is 2 dB [P] over what it was just after the
    failure: the limit is lifted;
  - 4 bursts [P] did not fail since, an L or S frame counting for 1/8 of a
    burst while slices are wanted: the limit goes up just enough for one more
    profile to be wanted. The count doubles at each new failure, up to 32
    bursts, and starts over when the limit was lifted by the MER.
- Lead-in: the longest part the peer did not hear of a transmission so far,
  plus 150 ms [P], and 600 ms at least until it has reported on 3 [P]
  immediate answers. What is lost may change from one transmission to the
  next, a repeater above all: a good one never shortens the lead-in again.
  - An immediate answer began within 100 ms of the end of what it answers.
    Only there does a short loss show that a short lead-in is enough, the
    radio of the peer having to receive again after its own transmission.
  - A shorter lead-in was not enough if the transmission got no answer, if
    only its elements were heard, or, for the called station, if the caller
    repeats a tx_seq already answered. The next ones have 200 ms [P] more
    than that one at least, 600 ms at most after one not heard, 1.5 s [P] at
    most after two in a row. The next immediate answer measured takes back
    what exceeds both 600 ms and the longest part not heard plus 150 ms.
  - It is 600 ms at least for CONNECT, ACCEPT and a transmission repeated
    without an answer, 600 ms for a DISC_ACK. An ACCEPT is known not to have
    been heard when the CONNECT of the same round comes again.
  - Each station has its own: the two directions may differ. This covers the
    radios, the squelch and a repeater alike.
- Opening a repeater: some close at once after a transmission too short to
  open them for good. The operator sets the length they need (0 without such
  a repeater). The caller then puts an OPENING ahead of its lead-in, so that
  the transmission lasts that long plus 1 s [P], when it has not heard the
  peer yet, or when 5 s [P] have passed since it heard the peer and since its
  own last transmission of that length. The called station answers while the
  repeater is open and never does it.

## 9. Host interface
TCP, control port 8300 and data port 8301 by default, with the published
VARA FM command set, so that Winlink Express, Pat and RMS Packet can drive
the modem. On the air the link is compatible with no other modem.
- The stream is passed through unchanged, with no compression.
- Object boundaries: bytes from the host form an object when the host has
  been silent 150 ms [P, step 6]. Messages of the Winlink exchange are
  followed by their blocks (SOH, STX, EOT) instead: when the peer accepts
  proposals (`FS`), the object ends with the EOT of the last message
  accepted, or after a silence of 2 s [P]. Programs cut the same message in
  blocks of different sizes, so the sizes announced by `FC` do not tell it.
- `BUFFER` counts the bytes of complete objects not yet confirmed by the
  peer. Bytes still being gathered are left out, and `BUFFER` is sent again
  each time some arrive: a program that waits for the buffer to empty before
  it goes on would otherwise never give a whole message. It is repeated every
  30 s during a session.
- `BUSY` tells V5 transmissions heard, not voice.

## 10. Targets (acceptance)
- S frame: decoded wherever ROBUST decodes, on bench cases S1, S4, S11, S12.
- End of reception to PTT: at most 0.5 s on the PC and on a Raspberry Pi 5.
- Two stations never key together on an error-free channel; every object
  delivered is exact.
- Whole session shorter than VARA FM Narrow at 15-30 dB for 1, 5, 30 and
  100 kB (`study/session_time.py`, then on the air).
- CPU: RX at most 0.5x realtime on a Raspberry Pi 4.
