# Linux Curve Shaper read check (SMU 0x84)

Date 2026-12-03. Machine: Ryzen 9 9950X, SMU 98.82.0 (ryzen_smu), ASUS BIOS 1804. Read-only: only `Smu::rsmu_read`
with message 0x84 (GetCurveShaperMargin) was sent; no other message id, nothing written to the SMU.

## Result: NOT VERIFIED. No decode exists, because the SMU returns no data.

0x84 answers status OK, but the answer args are the request args echoed back untouched. Raw args (six u32 words,
`smu_args` after the command; each call repeated twice, identical both times):

| arg0 sent | status | answer words 0..5 |
|---|---|---|
| 0 | OK | 00000000 00000000 00000000 00000000 00000000 00000000 |
| 1 | OK | 00000001 00000000 00000000 00000000 00000000 00000000 |
| 2 | OK | 00000002 00000000 00000000 00000000 00000000 00000000 |
| 3 | OK | 00000003 00000000 00000000 00000000 00000000 00000000 |
| 4 | OK | 00000004 00000000 00000000 00000000 00000000 00000000 |

The same transport returns real data for 0xD5 and 0x6D, so the driver path works. For 0x84 the firmware reports OK but
writes nothing back; there are no tier/margin words (no `tier = w & 0x7F`, no margin bytes) to decode. The Windows
bridge's UNKNOWN_CMD and this OK-with-no-payload look like the same thing: 98.82.0 does not implement GetCurveShaperMargin
in any readable form. The BIOS grid values (below) appear nowhere in the answer. arg0 is not a tier selector either:
it is only echoed.

## BIOS ground truth (`tune.bios`, layout asus-ocmr/1804), rows Min/Low/Med/High/Max x lowT/medT/highT

| row | lowT | medT | highT |
|---|---|---|---|
| Min | +23 | +23 | +17 |
| Low | +23 | +23 | +12 |
| Med | +23 | +9 | -2 |
| High | +23 | +2 | -2 |
| Max | +21 | 0 | -2 |

All 15 cells `enabled`. (These differ from the golden values in CONTRACTS because the BIOS setting has been changed since.)
ZenStates-Core's decode (word i = high<<24 | med<<16 | low<<8 | flag<<7 | tier) was tested against the zero/echo
words: it would produce "tier mismatch" for arg0=0 words and nothing matching the grid. Nothing reproduces the grid.

## What is missing

- A firmware that actually fills args for 0x84 (a newer AGESA/SMU), or a known different message/argument format for
  reading the live shaper on SMU 98.82. Only the Set message (0xA6) is documented, and it must never be sent from here.
- An "auto"/"disabled" example on the SMU side cannot be established either, since no non-echo word was ever seen.

Therefore the read path is unchanged: `shaper_read` stays Unsupported and probe keeps `shaper_read=false`.
Note: probe still records 0x84 as "OK, but ... no verified Curve Shaper decode yet"; the shaper_read bridge error text
still says UNKNOWN_CMD, which is stale on this machine (status is OK with an echoed payload) but left as-is on purpose.
