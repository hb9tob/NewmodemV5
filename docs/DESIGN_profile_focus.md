# Design note — searching fewer profiles during a confirmed burst

Status: possible evolution, not scheduled (2026-12-09). Nothing here changes
the receiver contract; `docs/V5_FRAME_SPEC.md` section 8 and CLAUDE.md rule 5
(stateless windows) stay in force until the user decides otherwise.

## Problem

Acquisition (one FFT cross-correlation template per profile, every window)
is ~90 % of the RX cost and grows with the number of profiles searched. On
2026-12-09 a Raspberry Pi 5 (5.2.0, RTL-SDR input, 15 profiles, journal
HB9TOB_213014_84fd0ea1) ran at 0.42 x realtime without signal and 0.46
median / 0.55 max during bursts; INSANE+ bursts went over the 0.5 budget
(median 0.51-0.52).

## Options

1. **Lock**: once a burst is confirmed, search only its profile until the
   burst ends. Estimated Pi load during a burst ~0.1-0.15 (not measured).
2. **Focus (softer)**: once a burst is confirmed, search its profile every
   window and the other profiles every N-th window (e.g. N = 4). Estimated
   ~0.15-0.2 during a burst; another station is seen at most N s late.
3. **Expected superframe**: once a burst is confirmed, the start of the
   next superframe is known (L_SF of the profile, SFO prior). Search only
   the expected profile while that superframe is due; if it is not found
   within the expected time plus a small margin, search every profile
   again. Same gain as the lock while the burst runs normally; a missing
   superframe (fade, end of burst without EOT, another station) costs at
   most one superframe plus the margin before the full search resumes.
   Margin to set from the timing spread of real bursts (SF arrivals were
   within ~0.5 s of their nominal spacing on 2026-12-09).

Idle load is unchanged in all three (every profile must be searched without
signal).

## Constraints if it is ever done

- Confirm on a CRC-valid CTRL or META, never on a bare detection: spurious
  detections are common (35 on one station on 2026-12-09) and would blind
  the receiver to the other profiles.
- Release on EOT, on `SignalLost`, or after a short timeout without a
  superframe (the EOT may be lost; through the repeater the next station may
  answer 2-3 s later).
- A station that starts right after another one, on another profile, loses
  its head until the release (option 1), up to N s (option 2) or until
  the next superframe of the previous burst is missed (option 3).
- Option 3 needs no timeout of its own: the expected-time check is the
  release. A station that starts right after another one is found at the
  first missed superframe of the previous burst (or at its EOT).
- Options 1 and 3 are hard cross-window commitments: they need a change of
  spec section 8 and of CLAUDE.md rule 5. Option 2 is a hint, closer to the
  current rule, but the spec should still state it.

## To measure first

Real CPU gain of each option on the Pi, and the head lost by a station that
follows another one immediately, on the bench.
