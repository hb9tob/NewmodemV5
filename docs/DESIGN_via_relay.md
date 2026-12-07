# Design note — forwarding a file through the repeater ("via")

Status: idea, not scheduled (2026-12-07). Nothing here changes the frame
format; `docs/V5_FRAME_SPEC.md` stays the single source of truth.

## Problem

On 2026-12-07 evening HB3YNJ reached the HB9MM repeater at ~10-11 dB at all
six receivers (same value and same steps at every receiver, so the loss is
on the HB3YNJ -> repeater path), while stations hearing HB3YNJ directly had
a good Es/N0. Through the repeater only NORMAL/ROBUST are safe; one 49 kB
image took five attempts and reached two stations out of six.

## Idea

A station B that hears the originator A directly decodes the file, then
sends the **same session** through the repeater, with fresh packets:

1. A transmits as usual on the repeater input.
2. B listens on the repeater input ("reverse") while A transmits, and
   decodes at a good SNR. The repeater's degraded copy still reaches the
   others, who keep whatever packets they get.
3. B goes back to the output and presses "Relay" on the received file: a
   continuation burst of A's session, ESIs above those A sent.
4. Receivers merge both sources in their session store (keyed by
   session_id and ESI, whoever transmits).

Order of magnitude for the 49 kB image: NORMAL through the repeater with
30 % repair ~4 min; A -> B direct in INSANE++ (~45 s) then B -> repeater in
INSANE++ (~45 s) ~1.5 min, and every receiver at ~20 dB instead of ~11.

## What already exists

- Continuation bursts: `first_esi` / `BurstSize::Packets` in `v5-link`,
  `encode_packets_range` in `v5-framing` (the "TX more" top-ups).
- B holds the decoded payload, filename and originator callsign, so it can
  rebuild the identical `PayloadEnvelope`, hence the same session_id
  (`v5_link::session_id_of`).
- RX session store merges packets by session_id and ESI, independent of the
  transmitting station.

## Points to settle

1. **Same profile.** `compute_session_id` hashes the profile index and the
   packet size (`t_bytes`) depends on the profile: a forward in another
   profile is a new session (decodes alone, does not merge with the
   repeater copy). Rule: forward in the originator's profile.
   Side effect seen on 2026-12-07: HB3YNJ's attempts in INSANE+, TURBO+,
   HIGH+ and a recompressed image were four separate sessions; nothing
   accumulated between attempts.
2. **ESI range.** B does not know how far A went. Start above A's packet
   count read from the session (META), or above a large fixed offset; two
   forwarders of the same session need disjoint ranges.
3. **Identification of B.** The envelope (hashed into session_id) carries
   A's callsign, so B's burst does not identify B. Either a "via" field
   outside the envelope (CTRL/META: frame format change, spec decision),
   or B identifies by voice/CW (no format change).
4. **Manual first.** A "Relay" button on a received file, operator
   triggered. An automatic digipeater (forward everything from X) brings
   unattended-operation rules, loops, collisions and the lack of busy
   channel detection; later, if ever.

## Scope of a first version (manual, voice ID)

GUI action on a decoded session + `tx_session` continuation with the
rebuilt envelope and an ESI offset; a TX -> channel -> RX test showing two
sources merging into one session. No frame or spec change.
