# Pinned contracts

`spec/sophia-shell-files-v1.kdl` is a pinned copy of the file contract Sophia
owns (`protocol/sophia-shell-files-v1.kdl` in the Sophia repository).
`spec/sophia-shell-files.md` is the normative text of the file
contract (custody, retry, snapshot pins, role outcomes) that the client
implements, `spec/sophia-wm-files.md` the envelope, custody and retry rules
it adopts, `spec/sophia-9p-profile.md` Sophia's 9P2000.L subset, and
`spec/references/diod-9p2000L-protocol.md` the pinned dialect text, which is
GPL-licensed and kept for reference only under its own notice.
`spec/sophia-lock-files-v1.kdl`, `spec/sophia-lock-files.md` and
`spec/golden/sophia-lock-files-v1.records` are the lock provider contract, its
text and Sophia's golden records, which `sophia-lock-protocol` must render
byte for byte. They are pinned from Sophia's signed master merge `61d545c90`,
but the contract still marks itself revision 1 (draft): the lock codec is
experimental and can change incompatibly until Sophia accepts the contract
explicitly. A lock provider only renders: the contract carries no secret and no
unlock.
`spec/SHA256SUMS` holds every digest; Sophia's gate refuses a vendored SDK
whose copies differ from its own.

## Native applications

The [application files](../spec/native-application-files.md),
[record schema](../spec/sophia-application-files-v1.kdl) and
[examples](../spec/golden/sophia-application-files-v1.tsv) cover window
lifetime and input. [Application pixels v2](../spec/sophia-application-pixels-v2.md)
adds an explicit choice for a single connection. Its
[schema](../spec/sophia-application-pixels-v2.kdl) and
[vectors](../spec/golden/sophia-application-pixels-v2.tsv) use the
same layouts and image size checks as version 1.

## Shared pixel records

The [contract](../spec/sophia-shared-pixel-memory.md) and
[KDL](../spec/sophia-shared-pixel-memory-v1.kdl) define version 1.
The independent codec in `sophia_shell_protocol::pixel_ring` checks
1,755 records, 35 layouts and 86 admissions from `spec/golden/`.
Host qualification and channel negotiation remain separate.

## Private Linux panel fixture

The [test profile](../spec/private-panel-pt3.kdl) and [four example
records](../spec/golden/private-panel-pt3.tsv) cover a single 1920 by 24
bar with full damage. Session supplies equal epochs, one output and one
allocation. One loan may be outstanding. Reuse the source only after
successful status and producer release. The destination has its own
retirement and last-reader return. Loss, timeout or refusal ends the
trial without replay. The fixture cannot authorize a host, exercise frame
transactions or negotiate a public replacement for revision 10.

The opt-in `experimental-panel-pt3` feature in `sophia-shell-client`
provides the `private-panel-pt3` example. Supply its executable to
Sophia's `sdk_panel_with_window_and_neighbours` test through
`SOPHIA_PRIVATE_PANEL_PEER`. The child owns both sockets. Drawing borrows
the source through release, and collecting waits for all destination
returns. Each operation consumes the owner, so failure closes the channel.
