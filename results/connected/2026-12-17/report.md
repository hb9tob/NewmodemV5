# Connected burst study

> **The channel of this run is too narrow. Do not use its thresholds.** The
> `hb9mm` preset of `study/nbfm_channel_sim.py` loses 22 dB at 3000 Hz per
> hop, so about 44 dB over 2 hops; the sounder measured 6 dB end to end
> through HB9MM. The simulator is to be redone from a new measurement session,
> then this study run again. Until then:
>
> - the SNR and MER thresholds, and the failure of INSANE+ and INSANE++ over
>   2 hops (no threshold up to 38 and 41 dB in a separate run), say nothing
>   about a real repeater;
> - N_MIN = 4 stays provisional. Short superframes mostly did as well as full
>   ones, except TURBO++ (and less clearly TURBO+) on the faded channel, with
>   few superframes per point;
> - in the size tables `>` also covers sizes that stayed under 10 % loss over
>   the whole range (the tool now tells the two apart);
> - processing times do not depend on this channel.

## Processing time

One thread, 4 codewords and a full superframe, 28 dB, linear channel. `build`: tables of one superframe size.

| profile | build 4, ms | decode 4, ms | build N, ms | decode N, ms | share of realtime |
|---|---:|---:|---:|---:|---:|
| HIGH | 13.0 | 6.8 | 32.3 | 26.1 | 0.007 |
| HIGH+ | 11.7 | 6.1 | 31.8 | 26.2 | 0.007 |
| HIGH++ | 11.0 | 5.7 | 32.1 | 28.1 | 0.007 |
| TURBO+ | 10.7 | 5.0 | 30.9 | 28.8 | 0.007 |
| TURBO++ | 9.8 | 5.7 | 30.2 | 31.2 | 0.008 |
| INSANE+ | 9.8 | 5.0 | 31.8 | 29.4 | 0.008 |
| INSANE++ | 9.0 | 5.2 | 32.6 | 32.4 | 0.008 |
| HIGH8 | 17.0 | 10.1 | 31.0 | 23.3 | 0.006 |
| TURBO8 | 16.7 | 9.7 | 31.2 | 25.9 | 0.007 |
| INSANE8 | 9.9 | 5.5 | 30.0 | 27.7 | 0.007 |
| HIGH4 | 17.5 | 11.7 | 30.2 | 22.8 | 0.006 |
| TURBO4 | 17.4 | 11.3 | 30.1 | 25.2 | 0.007 |
| INSANE4 | 17.3 | 11.5 | 30.1 | 26.3 | 0.007 |

## Thresholds, full superframes

SNR (dB, in the audio band) where the codeword loss falls to 10 % and 1 %, and MER (dB) measured by the receiver at the 1 % point. SNR step 1 dB, 6 superframes per point.

| profile | net bit/s | 1 hop, 10 % | 1 hop, 1 % | MER | 2 hops, 10 % | 2 hops, 1 % | MER |
|---|---:|---:|---:|---:|---:|---:|---:|
| HIGH | 5550 | 9.0 | 10.6 | 11.2 | 11.9 | 12.0 | 11.0 |
| HIGH+ | 6665 | 13.9 | 14.1 | 13.9 | 14.9 | 15.7 | 14.3 |
| HIGH++ | 7870 | 16.7 | 17.0 | 16.6 | 17.6 | 18.0 | 16.4 |
| TURBO+ | 8020 | 14.8 | 15.0 | 13.8 | 19.9 | 20.8 | 14.2 |
| TURBO++ | 9466 | 17.1 | 17.9 | 16.7 | 22.0 | 23.0 | 16.8 |
| INSANE+ | 8923 | 15.8 | 16.0 | 13.9 | - | - | - |
| INSANE++ | 10537 | 18.0 | 18.9 | 16.9 | - | - | - |
| HIGH8 | 4163 | 3.6 | 10.5 | 11.6 | 8.9 | 9.5 | 8.9 |
| TURBO8 | 5011 | 5.0 | 8.3 | 9.2 | 12.7 | 13.0 | 9.0 |
| INSANE8 | 5574 | 8.8 | 9.3 | 9.1 | 17.7 | 20.3 | 9.6 |
| HIGH4 | 2775 | -0.9 | 0.6 | 6.8 | 4.5 | 4.9 | 5.9 |
| TURBO4 | 3338 | -0.2 | 0.8 | 6.4 | 7.2 | 8.6 | 5.8 |
| INSANE4 | 3716 | 0.2 | 2.5 | 6.6 | 9.8 | 10.5 | 5.2 |

## Superframe size, 1 hop

SNR (dB) needed for 10 % codeword loss, above that of the full superframe, by codewords in the superframe. At least 72 codewords per size and SNR, SNR step 0.5 dB; `>` = out of the range swept.

| profile | 1 | 2 | 3 | 4 | 5 | 6 | 8 | N |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| HIGH | +0.2 | -0.0 | +0.2 | +0.9 | -0.3 | +1.2 | > | 12 |
| HIGH+ | -0.1 | -0.1 | -0.2 | -0.0 | -0.1 | -0.1 | -0.2 | 15 |
| HIGH++ | -0.4 | -0.5 | -0.4 | -0.3 | -0.1 | -0.2 | -0.5 | 18 |
| TURBO+ | -0.1 | +0.0 | -0.2 | +0.1 | +0.1 | +0.1 | -0.2 | 18 |
| TURBO++ | +0.2 | +0.0 | +0.2 | +0.1 | -0.1 | +0.2 | -0.0 | 21 |
| INSANE+ | -0.1 | -0.1 | -0.1 | +0.1 | -0.1 | -0.3 | -0.1 | 20 |
| INSANE++ | > | > | > | > | > | > | > | 24 |
| HIGH8 | +0.2 | -0.0 | +0.3 | -0.0 | +0.5 | -0.0 | +0.6 | 9 |
| TURBO8 | > | -0.1 | -0.4 | > | -0.3 | -0.1 | -0.2 | 11 |
| INSANE8 | +0.4 | -0.2 | +1.0 | +0.8 | +1.0 | -0.0 | +1.1 | 12 |
| HIGH4 | +0.6 | +0.5 | +0.5 | +0.7 | +0.7 |  |  | 6 |
| TURBO4 | +0.5 | +0.5 | +0.1 | +0.5 | +0.4 | +0.3 |  | 7 |
| INSANE4 | -0.7 | -0.9 | -0.4 | -1.2 | -0.7 | -0.5 |  | 8 |

## Superframe size, 2 hops

SNR (dB) needed for 10 % codeword loss, above that of the full superframe, by codewords in the superframe. At least 72 codewords per size and SNR, SNR step 0.5 dB; `>` = out of the range swept.

| profile | 1 | 2 | 3 | 4 | 5 | 6 | 8 | N |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| HIGH | +0.0 | -0.1 | +0.0 | +0.1 | -0.1 | +0.2 | +0.2 | 12 |
| HIGH+ | -0.0 | +0.0 | -0.1 | +0.0 | +0.0 | -0.1 | -0.1 | 15 |
| HIGH++ | -0.5 | -0.5 | -0.5 | -0.4 | -0.4 | -0.4 | -0.6 | 18 |
| TURBO+ | +0.2 | +0.3 | -0.0 | +0.0 | +0.1 | +0.1 | -0.1 | 18 |
| TURBO++ | > | -0.0 | -0.1 | -0.1 | -0.4 | -0.1 | -0.1 | 21 |
| INSANE+ | > | > | > | > | > | > | > | 20 |
| INSANE++ | > | > | > | > | > | > | > | 24 |
| HIGH8 | -0.1 | -0.1 | +0.1 | -0.0 | -0.0 | -0.1 | -0.0 | 9 |
| TURBO8 | +0.1 | +0.0 | -0.1 | -0.2 | -0.1 | -0.3 | -0.2 | 11 |
| INSANE8 | +0.4 | +0.0 | +0.3 | -0.4 | -0.2 | -0.2 | +0.1 | 12 |
| HIGH4 | +0.0 | +0.5 | +0.5 | +0.1 | +0.4 |  |  | 6 |
| TURBO4 | -0.2 | -0.1 | -0.2 | +0.2 | +0.2 | -0.2 |  | 7 |
| INSANE4 | +0.0 | -0.2 | -0.5 | -0.1 | -0.1 | +0.0 |  | 8 |

## Superframe size, fading

Codeword loss (%): 2 hops, TX overdriven by 6 dB, echo 20 us -3 dB with 0.3 Hz Doppler, SNR = 2-hop threshold plus the offset.

| profile | offset dB | 1 | 2 | 3 | 4 | 5 | 6 | 8 | N |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| HIGH | +2 | 6 | 1 | 6 | 4 | 2 | 3 | 5 | 11 |
| HIGH | +5 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| HIGH | +8 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| HIGH+ | +2 | 12 | 4 | 8 | 7 | 3 | 12 | 7 | 10 |
| HIGH+ | +5 | 3 | 0 | 1 | 0 | 0 | 3 | 4 | 3 |
| HIGH+ | +8 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 |
| HIGH++ | +2 | 19 | 10 | 22 | 21 | 14 | 15 | 14 | 16 |
| HIGH++ | +5 | 12 | 6 | 12 | 12 | 8 | 7 | 12 | 14 |
| HIGH++ | +8 | 8 | 1 | 3 | 3 | 1 | 4 | 6 | 8 |
| TURBO+ | +2 | 54 | 22 | 25 | 29 | 14 | 21 | 20 | 19 |
| TURBO+ | +5 | 29 | 14 | 10 | 14 | 8 | 8 | 14 | 14 |
| TURBO+ | +8 | 12 | 6 | 1 | 0 | 0 | 3 | 3 | 9 |
| TURBO++ | +2 | 100 | 93 | 75 | 74 | 69 | 26 | 60 | 45 |
| TURBO++ | +5 | 90 | 60 | 29 | 35 | 37 | 4 | 20 | 17 |
| TURBO++ | +8 | 67 | 24 | 14 | 18 | 13 | 3 | 15 | 13 |
| INSANE+ | +2 |  |  |  |  |  |  |  | - |
| INSANE+ | +5 |  |  |  |  |  |  |  | - |
| INSANE+ | +8 |  |  |  |  |  |  |  | - |
| INSANE++ | +2 |  |  |  |  |  |  |  | - |
| INSANE++ | +5 |  |  |  |  |  |  |  | - |
| INSANE++ | +8 |  |  |  |  |  |  |  | - |
| HIGH8 | +2 | 14 | 10 | 6 | 6 | 6 | 8 | 6 | 10 |
| HIGH8 | +5 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| HIGH8 | +8 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| TURBO8 | +2 | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 1 |
| TURBO8 | +5 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| TURBO8 | +8 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| INSANE8 | +2 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 |
| INSANE8 | +5 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| INSANE8 | +8 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| HIGH4 | +2 | 12 | 28 | 14 | 29 | 22 |  |  | 22 |
| HIGH4 | +5 | 0 | 0 | 1 | 0 | 1 |  |  | 6 |
| HIGH4 | +8 | 0 | 0 | 1 | 0 | 1 |  |  | 0 |
| TURBO4 | +2 | 12 | 11 | 3 | 10 | 8 | 8 |  | 8 |
| TURBO4 | +5 | 0 | 0 | 0 | 0 | 0 | 0 |  | 0 |
| TURBO4 | +8 | 0 | 0 | 0 | 0 | 0 | 0 |  | 0 |
| INSANE4 | +2 | 1 | 1 | 4 | 1 | 2 | 0 |  | 5 |
| INSANE4 | +5 | 0 | 0 | 0 | 0 | 0 | 0 |  | 0 |
| INSANE4 | +8 | 0 | 0 | 0 | 0 | 0 | 0 |  | 0 |
