# Changelog

## [Unreleased]

### Fixed (TypeScript client)

- Reconnecting with the same `URL` object works. `FreenetWsApi` added its query
  parameters to the caller's URL, so the second connection sent each of them
  twice and the node refused it with HTTP 400. The URL is no longer modified.
- An error for a request that already settled or timed out no longer fails every
  other pending request. Errors that name no contract requested on the connection
  still do, and so do errors that name only a missing related contract, which is
  not the contract that failed. Such an error was also attributed to a pending
  request for the related contract, leaving the failed `put()` or `update()` to
  time out.
- When one response settles several concurrent `put()`s for a contract, a further
  response for it can no longer settle a pending `put()` of another contract.
- A `ResponseHandler` callback that throws no longer leaves the matching promise
  waiting for its timeout. The exception still reaches `window.onerror` in
  browsers (through `reportError`); elsewhere it is logged with `console.error`
  instead of escaping from the socket's event listener.
- A request made on a closing or closed connection rejects at once instead of
  after 30 seconds. `disconnect()` on such a connection does nothing.

### Fixed (chunked transfers and native client)

- Chunked transfers that take longer than 60 seconds are no longer lost. The
  reassembly buffer (Rust and TypeScript) now drops a stream only when no chunk
  of it has arrived for 60 seconds, not 60 seconds after it began. The node uses
  the same buffer for uploads, so slow uploads need a node built with this
  version.
- A transfer that does expire is now reported, once: its next chunk returns the
  new `StreamError::Expired` (TypeScript: throws a `StreamError`), and the rest
  of it is ignored. Before, late chunks opened a new stream that could never
  complete, and nobody was told. Code that matches `StreamError` exhaustively
  needs an arm for the new variant.
- Native `WebApi`:
  - `send()` no longer hangs while responses are unread. Up to 64 unread
    responses (or 64 MiB) are held for the caller; beyond that the client stops
    reading the socket, as before.
  - `recv()` and the `Stream` side return a streamed response only after the
    non-streamed responses that the node sent before it. Before, it could
    overtake one.
  - `recv()`, `recv_stream()` and `send()` no longer hang when the connection
    closes in the middle of a streamed response.
  - Dropping a `WsStreamHandle` before its stream ends no longer closes the
    connection later. The rest of that stream is discarded.
  - As a `Sink`, it no longer uses a full CPU core while its request channel is
    full (#141), and `feed`, `send_all` and `forward` no longer hang.

## [0.12.4]

### Added — per-contract client unsubscribe

- `ContractRequest::Unsubscribe { key }` drops the sending client's own
  subscription to one contract: its update notifications stop and its slot
  toward the node's per-client subscription limit is released, without closing
  the connection. Other subscribers to the contract are unaffected. Answered
  with the new `ContractResponse::UnsubscribeResponse { instance_id,
  was_subscribed }`; unsubscribing from a contract the client is not subscribed
  to is not an error (`was_subscribed: false`).
- Appended last in both enums (bincode tag 4 and 6) and in the flatbuffers
  unions (`ContractRequestType::Unsubscribe` = 5,
  `ContractResponseType::UnsubscribeResponse` = 7), so no existing tag moves.
  A node older than this cannot decode the request. It replies with an error
  and keeps the connection open (nodes built on stdlib 0.8.4 or later; an older
  flatbuffers decoder panics the connection's task instead). A client that must
  also work with such nodes can fall back to closing its connection. The node
  sends the response only in reply to the request, so it never reaches a client
  that does not know it.
- TypeScript: regenerated bindings (`Unsubscribe`, `UnsubscribeResponse`),
  `FreenetWsApi.unsubscribe(new UnsubscribeRequest(key))` (resolves with
  `wasSubscribed`), and an optional `ResponseHandler.onUnsubscribeResponse`.
  A node that predates unsubscribe answers with an error that cannot name the
  contract; the TS client recognises the refusals network-mode nodes send and
  attributes them to the oldest pending `unsubscribe()` instead of failing
  every in-flight request on the connection. Other unattributable errors still fail every pending request.
- An update notification sent before the node handled the unsubscribe can still
  arrive after the reply.

## [0.12.3]

### Fixed

- `ClientError::into_fbs_bytes()` now tags the FlatBuffers `HostResponse` union as `HostResponseType::Error` instead of `HostResponseType::Ok`.
- `HostResponse::Ok::into_fbs_bytes()` now supplies the required `Ok.msg` field (`""`) instead of panicking inside `FlatBufferBuilder`.
- `ContractResponse::SubscribeResponse` now encodes as `ContractResponseType::SubscribeResponse` with its `subscribed` flag instead of falling back to `PutResponse`.
- `HostResponse::QueryResponse::into_fbs_bytes()` now returns an error instead of panicking with `unimplemented!()`.
- `InboundDelegateMsg::try_decode_fbs()` now validates `DelegateContext` byte length against `DelegateContext::MAX_SIZE` and returns a deserialization error instead of asserting.

## [0.12.2]

### Added

- `#[contract(update_validates)]` additionally exports `__frnt__update_validates() -> i32`, declaring that `update_state` validates its own output so a node may skip redundant `validate_state` calls on states it already stores. No change without the argument.

### Changed

- `#[contract(...)]` on a raw `ContractInterface` impl now rejects unknown arguments with a compile error (it used to ignore every argument), so a misspelled `update_validates` cannot silently drop the opt-in.

## [0.12.1]

### Added — periodic wake-ups, declared in the manifest

```rust
#[delegate(manifest(
    lifecycle = [NodeStarted],
    capabilities = [Background],
    wakeups = [heartbeat = 300],
))]
impl DelegateInterface for MyDelegate { /* ... */ }
```

- `DelegateManifest::wakeups` (`WakeupSchedule { tag, every_secs }`), written by
  `#[delegate(manifest(wakeups = [tag = seconds, ...]))]`. A node that
  implements it (a freenet-core release after this one) delivers
  `InboundDelegateMsg::WakeupFired { tag }` (wire tag 9, unchanged since
  0.10.0) on that schedule with no app open, under the same conditions as
  lifecycle events: the manifest lists it and the delegate's app holds the
  user's `Background` grant.
- `DelegateManifest::effective_wakeups` is the node's reading: intervals
  clamped to `[MIN_WAKEUP_INTERVAL_SECS, MAX_WAKEUP_INTERVAL_SECS]` (60 s to
  7 days), tags of 1 to `MAX_WAKEUP_TAG_BYTES` (64) bytes, a repeated tag keeps
  its first entry, at most `MAX_WAKEUPS` (4). The macro refuses out-of-range
  entries at compile time instead, and asserts them against the stdlib's own
  constants, so a macros crate looser than its stdlib fails to compile (and a
  stdlib without wake-ups has no such constants, so it fails too).
- `DelegateManifest::with_wakeup` and `wants_wakeups`.

**Why a manifest entry, not a call.** The 0.10.0 request half
(`DelegateCtx::schedule_wakeup`, host import
`__frnt__delegate__schedule_wakeup`) was removed in 0.11.0 because a delegate
importing a function the node does not provide fails to instantiate. It stays
removed. A manifest field is ignored by nodes that do not know it (the 0.12.0
reader skips unknown JSON fields), so one delegate build works on nodes with
and without wake-ups: it loads and gets its lifecycle events everywhere, and
receives `WakeupFired` only where the node supports it.

**Compatibility.** Patch release. No new host import and no wire-format change.
A manifest without wake-ups serializes byte-identically to 0.12.0 (the field is
omitted when empty), so upgrading changes nothing about the manifest SECTION.
Rebuilding a delegate against a different stdlib still changes its WASM, and so
its key, as any rebuild does (stdlib version strings end up in the module);
plan the usual migration. Requires `freenet-macros` 0.3.1 for the `wakeups`
argument.

Two things for authors targeting nodes that predate wake-ups (freenet-core
v0.2.138 and earlier): such a node asks for `Background` only when a lifecycle
kind is listed, so declare one (e.g. `NodeStarted`) alongside `wakeups`; and it
stores the manifest re-serialized without `wakeups`, so the node that adds
wake-ups must re-read the manifest from the delegate's code (freenet-core does
this at start-up).

The tag limit is 64 bytes. (The removed 0.10.0 run-time request allowed 128;
nothing that used it ever ran, since no node provided it.)

## [0.12.0]

### Added — delegate manifests and lifecycle events

A delegate can now declare, inside its own WASM, what it wants from the node:

```rust
#[delegate(manifest(lifecycle = [Installed, NodeStarted], capabilities = [Background]))]
impl DelegateInterface for MyDelegate { /* ... */ }
```

- `DelegateManifest`, `LifecycleKind`, `Capability` and `LifecycleEvent`
  (new module, re-exported from the prelude). The macro writes the manifest as
  JSON into a WASM custom section named `freenet-manifest`;
  `DelegateManifest::from_wasm` reads it back without running any code.
- `InboundDelegateMsg::Lifecycle(LifecycleEvent)`, appended at wire tag **10**.
  `LifecycleEvent::Installed` arrives once when the delegate is installed on a
  node; `LifecycleEvent::NodeStarted { down_since_ms }` after each node start.

**Compatibility.** A delegate built against an older stdlib cannot decode tag
10, so a node must send `Lifecycle` only to delegates whose manifest lists the
event's kind; a delegate without a manifest never receives one. The macro names
every listed kind through `freenet_stdlib::prelude`, so it cannot emit a kind
the delegate's own stdlib lacks. Listing a lifecycle kind requires
`capabilities = [Background]`: a node that implements delivery (a freenet-core
release after this one) also requires the user's grant of it for the
delegate's app. Older nodes ignore the manifest section, and a delegate with a
manifest keeps working there in the foreground-only mode it has today.

Manifest entries are names, forever; `manifest_version` is informational and
readers never gate on it. A reader decodes an entry it does not know (an
unknown name, or a non-string value) as `Unknown` and keeps the rest.

The manifest is JSON rather than bincode so that nodes can read manifests
written by *newer* stdlib releases: unknown fields are ignored and unknown
capability or lifecycle names decode as `Unknown` instead of rejecting the
manifest.

**Why a minor bump.** Nothing here is source-breaking, but the new variant
changes every delegate's decoder, so rebuilding any delegate against this
release changes its WASM and therefore its delegate key. A minor bump keeps
`cargo update` from doing that silently; adopt it deliberately, with the
app's migration path (freenet-migrate) in place. Declaring a manifest changes
the key again, since the section is part of the module.

Requires `freenet-macros` 0.3.0 (the `manifest(...)` argument); publish it first. `#[delegate]`
now rejects arguments it does not understand instead of ignoring them, which is
why the macros crate takes a minor bump. The macro checks at compile time that
it agrees with the stdlib on the section name and format version. One manifest
per WASM module: a second `manifest(...)` in the same crate is a compile error
on wasm targets.

## [0.11.0] - 2026-09-21

### Removed — seven delegate host imports no released freenet-core provides

`rust/src/delegate_host.rs` declared seven `extern "C"` host imports that
freenet-core 0.2.136 does not register. A delegate that **calls** one compiles
and links normally, then fails at module instantiation with a missing-import
error. Removing the declarations turns that into a compile error instead, at the
call site, before anything is published.

Three were withdrawn from the node in freenet-core#5638:

| removed import | removed wrapper |
|---|---|
| `__frnt__delegate__put_contract_state` | `DelegateCtx::put_contract_state` |
| `__frnt__delegate__update_contract_state` | `DelegateCtx::update_contract_state` |
| `__frnt__delegate__subscribe_contract` | `DelegateCtx::subscribe_contract` |

Four were never registered by any released freenet-core:

| removed import | removed wrapper |
|---|---|
| `__frnt__delegate__subscribe_contract_checked` | `DelegateCtx::subscribe_contract_checked` |
| `__frnt__delegate__list_subscriptions_len` | *(internal to `list_subscriptions`)* |
| `__frnt__delegate__list_subscriptions` | `DelegateCtx::list_subscriptions` |
| `__frnt__delegate__schedule_wakeup` | `DelegateCtx::schedule_wakeup` |

`subscribe_contract_checked` and `schedule_wakeup` were added in 0.10.0 and
never worked on any node. 0.10.0's own documentation told delegate authors to
**prefer** `subscribe_contract_checked` over `subscribe_contract`.

Also removed, because they existed only to serve the above:

- `SubscribeOutcome` (with `CODE_PINNED`, `CODE_NOT_PINNED`, `from_code`,
  `is_pinned`) and its prelude re-export
- `MAX_SUBSCRIPTION_LIST_BYTES`, `MAX_WAKEUP_TAG_BYTES`, `MIN_WAKEUP_DELAY`,
  `clamp_wakeup_delay`
- `encode_contract_id_list` / `decode_contract_id_list` and their prelude
  re-exports — the wire codec for the subscription list, which now has no
  producer or consumer

**Breaking.** Source-breaking for any crate naming those items; a minor bump
signals it on 0.x. Delegate WASM already built against 0.10.0 is unaffected —
it keeps whatever imports it compiled with, and those that call a removed
function fail to instantiate exactly as they do today. 0.10.0 is **not yanked**.

**What to use instead.** Write and subscribe by emitting the corresponding
`OutboundDelegateMsg` — `PutContractRequest`, `UpdateContractRequest`,
`SubscribeContractRequest` — which go through the node's normal contract path
and, since freenet-core#5615, reach the network. There is no replacement for
`list_subscriptions` or `schedule_wakeup`; neither ever had a host
implementation to replace.

`DelegateCtx::get_contract_state` and `get_contract_state_len` are **unchanged
and still supported** — `freenet_delegate_contracts` now holds only that read.

`InboundDelegateMsg::WakeupFired` is **left in place** at bincode variant tag 9,
and is documented at the variant so it is not tidied away later. It is the
delivery half of scheduled wakeup; with the request half gone nothing can ask
for a wakeup, so it is unreachable rather than harmful. Deleting it would be a
wire-format change on a pinned enum, and freenet-core's host-side
implementation exists on an unmerged branch, so the feature is expected to
return — restoring it means landing both halves together.

### Added — a guard against declaring imports the host does not provide

New module `freenet_stdlib::host_imports`.

`DECLARED_HOST_IMPORTS` is a checked-in list of every WASM host import this
crate declares, as `(module, name)` pairs. A test parses the crate's own
`extern "C"` blocks and fails if the list and the source disagree, so adding or
removing an import is a deliberate edit a reviewer sees rather than a silent
divergence. It matches only a `fn` declaration line inside an extern block, not
a mention of the name in prose, and a companion test walks `src/` so a new file
with an extern block cannot escape the scan.

Nothing previously detected this class of drift, which is how seven imports
accumulated. The constant is **public** so freenet-core can assert its own
linker registration set against it without cross-repo file plumbing; that half
is tracked separately.

### Documentation

- **`WIRE-FORMAT.md`** — what is safe to change on the host↔delegate wire and
  what is not, established by running bincode rather than by reading its docs.
  Records three results that contradict the common intuition: appending an enum
  variant and appending a struct field break in *opposite* directions;
  `#[non_exhaustive]` has **no effect** on the wire (byte-identical output) and
  is purely a `match` attribute; and `#[serde(other)]` **does** absorb an unknown
  tag in bincode 1.x, converting a clean decode error into silent corruption of
  whatever follows it — though only once the unknown variant carries a payload,
  which is exactly why it misleads.

  Also covers rebasing a stacked branch after the PR below it is **squash**
  merged (a plain `git rebase origin/main` replays the whole merged change —
  use `--onto`), that a **stacked PR runs none of the Rust CI jobs** here
  because `ci.yml` triggers only on PRs targeting `main`, and why a delegate
  should prefer a relative delay to an absolute deadline: it *can* read a clock
  (`freenet_time::__frnt__time__utc_now` is registered on the same linker as the
  delegate namespaces), but a deadline bakes the delegate's reading of it into a
  value only the host can act on.

  Also records that resolving a conflict in a **test module** by keeping both
  sides is safe for the content and not for the delimiters. Git's conflict
  regions are line ranges, so a `#[test]` attribute can end up in *leading*
  shared context: two branches each appending a test to one module resolve to a
  bare `fn`, which compiles, runs, and is quietly no longer a test — the suite
  green with one fewer test in it. The leading case is the one that bites, since
  a lost *trailing* brace is a hard error. Losing `#[cfg(test)]` on a module is
  *not* a silent mode: every test still runs and the build gets noisier.
  Linked from CONTRIBUTING.md, and at the repo root rather than `docs/` because
  a bare `docs` line in `.gitignore` makes that directory untracked and
  `ci.yml`'s `paths-ignore` skips it.

## [0.10.0] - 2026-09-07

*Section boundaries below were reconstructed after the fact: 0.9.0 and 0.10.0
were both published without their changelog entries being moved out of
`[Unreleased]`.*

### Added — a delegate can learn whether its subscribe has anything to fire on

`true` from `subscribe_contract` means "the node accepted the registration", and
says nothing about whether the node holds the contract. A node that knows the
contract's code but holds no state for it registers the interest and returns
`true`, identically to one that holds it — which is the ordinary situation at
startup, before the node has fetched the contract. The delegate believes it has
a live subscription and does not, and the only signal is a notification that
never arrives. On a payment address that is money. See freenet-core#5565.

- `DelegateCtx::subscribe_contract_checked(&[u8; 32]) -> Result<SubscribeOutcome, i64>`
- `SubscribeOutcome` — `Pinned`, `NotPinned`, or `Unrecognized(i64)`.
  `is_pinned()` is true only for `Pinned`: an outcome a given build cannot
  interpret is not evidence either way.

**`Pinned` is a statement about now, not a durability promise.** It means the
node holds state for the contract and has recorded the delegate's interest.
Under demand-driven hosting **no subscription of any kind is an absolute pin**,
and a delegate subscription is weaker still: it registers notification interest
only. On freenet-core as it stands (pre-#4669) it contributes **no hosting
demand**, and so does not affect eviction ordering at all — unlike a client
subscription, which is a ranking dimension. freenet-core#5493 implements #4669
and is open now, so that is current behaviour rather than a fixed property. The name
describes a live subscription, not a retained one. `NotPinned` is correspondingly
retryable, and clears as soon as the node holds the state.

**This check happens at subscribe time and nowhere else**, so a subscription that
was live can quietly stop being so. Re-checking without a UI attached needs a way
to run later: `DelegateCtx::schedule_wakeup` (freenet-stdlib#82, same release) is
that mechanism. Neither change alone closes the scenario in freenet-core#5565 —
this one lets a delegate learn the truth, and that one lets it ask again. Do not
read `Pinned` as fire-and-forget.

`subscribe_contract` is left **behaviourally unchanged**, deliberately. Altering
what it returns would change the behaviour of already-deployed delegate WASM.

**This is not a wire-format change.** It adds a host function and a plain Rust
type, so it consumes no bincode variant tag and cannot shift one — additive in
both directions, which a new enum variant would not be. A delegate that does not
import it is unaffected; one that does, on a node too old to provide it, fails to
**instantiate** with a named missing-import error rather than failing
mid-protocol at decode. Same reasoning as `list_subscriptions`.

Note this does **not** duplicate `list_subscriptions`: that reads the
subscription set, which contains accepted-but-unpinned registrations, so
introspection answers "what did I register?" and this answers "what actually got
pinned?".

The two outcome discriminants (`Pinned = 0`, `NotPinned = 1`) are part of the
host ABI once a node returns them, and are pinned by test. Requires a node
providing `__frnt__delegate__subscribe_contract_checked` in the
`freenet_delegate_contracts` namespace. **No released node does yet** — the host
half is freenet-core#5565.

### Added

- **`OutboundDelegateMsg::UnsubscribeContractRequest` and
  `InboundDelegateMsg::UnsubscribeContractResponse`**, both appended at bincode
  **tag 8** of their enum.

  freenet-core#2830 specified subscribe and unsubscribe together; only subscribe
  was built, and `crates/core/src/contract.rs` has carried the
  `TODO(#2830)` since. Until now the only way a delegate's subscription was
  released was the implicit cleanup when the delegate itself was unregistered,
  so a delegate that had finished with a contract kept holding interest in it
  for as long as the delegate existed.

  **Unsubscribing a contract the delegate is not subscribed to reports
  `Ok(())`.** Not a convenience: it is what the host does. Teardown goes through
  a removal path that is already a no-op for a client id that is not present, so
  an error return would have the host inventing a failure it did not have.

  **Appended, never inserted** — every existing tag is exactly where it was, so
  deployed delegate WASM is unaffected. Tag 8 was chosen deliberately in
  coordination with freenet-stdlib#82, which appends `ScheduleWakeup` /
  `WakeupFired` and now takes **tag 9**.

- **`DelegateCtx::list_subscriptions`** — a delegate can now ask the node which
  contracts it is subscribed to. Backed by two new V2 host functions in the
  `freenet_delegate_contracts` import namespace,
  `__frnt__delegate__list_subscriptions_len` and
  `__frnt__delegate__list_subscriptions`, with
  `encode_contract_id_list` / `decode_contract_id_list` as the shared codec.

  A delegate's subscription set lives in the node: the WASM is instantiated per
  invocation and dropped afterwards, so between invocations the delegate has no
  view of it. Until now it could only keep a parallel record in its secrets,
  which drifts from the node's exactly when it matters, or re-subscribe to
  everything on every wake.

  **Scoped honestly: this does not by itself deliver the restart-replay
  freenet-core#5467 asks for.** The node's delegate-subscription registry is
  in-memory, so a restart *loses* those subscriptions rather than replaying
  them, and after one this call correctly returns an empty list. It is the read
  side of that capability, and becomes load-bearing when freenet-core#4669
  part 3's durable store lands and there is something persistent to read back.
  Within a single node lifetime it is useful today.

  It returns `Result<Vec<[u8; 32]>, i64>`, not a bare `Vec`. An empty list and a
  failed enumeration mean opposite things to a caller deciding whether to
  re-subscribe, so they must not share a representation.

  **This is additive for every existing delegate**, and that was checked against
  a shipped artifact rather than assumed. River's deployed `chat_delegate.wasm`
  is built against stdlib 0.8.5, which already declares the five
  `freenet_delegate_contracts` externs — and `wasm-objdump -x` shows it imports
  **none** of them, only the four secrets functions and one logger it actually
  calls. The linker drops unreferenced externs, so declaring two more changes
  nothing for a delegate that does not call them. Had that not held, every
  delegate merely *rebuilt* against 0.10.0 would have acquired imports no
  deployed node provides and failed to instantiate everywhere.

  A delegate that *does* call it fails to **load** on a node that does not
  provide the imports — a named missing-import error at instantiation, rather
  than a silent failure mid-protocol. That is the reason for choosing a host
  function over a message variant.

  **Requires a node whose freenet-core registers these imports, and no released
  node does yet.** Host functions are registered by name and reference no stdlib
  type, so the stdlib version a node was built against guarantees nothing here;
  the core half is tracked separately.

### Fixed

- **`InboundDelegateMsg`'s doc comment claimed `OutboundDelegateMsg` was
  `#[non_exhaustive]`. It never has been.** The comment is corrected, and the
  asymmetry is now documented as the deliberate choice it is, on both enums.

  `OutboundDelegateMsg` is **staying** un-marked, and should not be "fixed" by
  marking it. Every variant is a request the host must act on, and freenet-core
  dispatches them in exhaustive matches with no wildcard (`contract.rs`, in the
  request loop and in the app-message filter). Marking the enum would force
  those to grow `_ =>` arms, and a newly added variant would then compile
  against the host with no arm of its own — the delegate's request falling into
  the wildcard, the call reporting success. The compile error is what prevents
  that, and it is the only thing that does. `InboundDelegateMsg` keeps the
  attribute because its consumers are third-party delegate WASM, which can
  reasonably ignore an unknown variant.

  The doc states two limits on that argument rather than overselling it: the
  compile error forces an *arm* to exist, not a working handler (this crate's
  own FlatBuffers encoder has explicit arms that log and drop), and it is **not**
  the bug behind this workstream — a delegate `SubscribeContractRequest` *is*
  handled today; its defect is that it registers no demand
  (freenet-core#4669), which is a different failure with a different fix.

- **`DelegateCtx::subscribe_contract`'s doc comment** said notification delivery
  was "a follow-up" (it works), and said nothing about whether a delegate
  subscription registers demand in the network.

  It now says that **whether it does is a property of the node, not of this
  library, and a delegate cannot detect which it has**. On nodes predating
  freenet-core#4669 a subscribe registers no demand at all — no pin, no renewal
  set, no eviction exemption — so the delegate sees remote updates only while
  something else keeps the node subscribed, typically an open UI client. Once
  #4669 lands it registers demand when the node is hosting the contract, and
  still does not when the node can resolve but is not hosting it, since a pin on
  a contract the node does not hold could be neither renewed nor reclaimed.

  The call reports success in every one of those cases and nothing
  distinguishes them, which is why this belongs at the call site rather than in
  an issue. It is deliberately phrased as current node behaviour with a tracking
  reference rather than as a property of the API, so that freenet-core#4669
  landing makes it incomplete rather than wrong.

### Internal — wire-format guards

- **Every variant of both delegate message enums now has its bincode tag
  pinned** (`delegate_msg_variant_tags_are_pinned`). The previous pin covered
  `InboundDelegateMsg`'s variant 0 alone, so any reorder that left
  `ApplicationMessage` first went undetected — including swapping
  `UserResponse` and `GetContractResponse`, which reassigns two tags and makes
  deployed delegate WASM decode each as the other, silently. That exact swap was
  written during the work that produced this pin, which is the argument for it.

  The guard fails closed in both directions: the tag map is an exhaustive
  `match`, so a new variant is a compile error until it is pinned, and a probe
  asserts that the next tag along does not decode, so a variant cannot be added
  without the count constants noticing.

- **The compatibility rules are now asserted, not just documented**
  (`delegate_wire_compat` in `delegate_interface.rs`, `struct_field_wire_compat`
  in `client_events.rs`). Worth reading before changing anything on the wire,
  because appending an enum variant and appending a struct field break in
  **opposite** directions:

  | change | old sender → new receiver | new sender → old receiver |
  |---|---|---|
  | append an enum variant | fine, old tags unchanged | hard error, unknown tag |
  | append a struct field | **hard error**, unexpected end of input | silently ignored *if the struct is terminal in its message*; **silent corruption** if it is not |

  So a struct field is the more dangerous of the two: bincode is positional and
  carries no field tags, so there is nothing for a decoder to skip, and
  `#[serde(default)]` does not help — it is a self-describing-format feature and
  protects the `serde_json` path only. The practical rule is to prefer a new
  enum variant over a new field on an existing wire struct, since a variant is
  only seen by a peer that asked for it.

  `NodeDiagnosticsResponse` happens to be terminal in its message, which is the
  only reason a field could be appended to it without corrupting anything after
  it. That property is now pinned rather than assumed.

### Added — scheduled-wakeup primitive for delegates

Lets an always-on delegate run periodic background work (key rotation, TTL
pruning, scheduled publication) without a connected UI, instead of pushing that
work into a client sync loop that stops when the tab closes.
Driving use case: freenet/river#228. Host half: freenet/freenet-core#3972.

- `DelegateCtx::schedule_wakeup(after: Duration, tag: &[u8]) -> Result<(), i64>`
  — a **host function**, in the `freenet_delegate_management` namespace.
- `InboundDelegateMsg::WakeupFired { tag: Vec<u8> }` — an inbound wire variant
  at **tag 9**, delivered when a scheduled wakeup fires.
- `MAX_WAKEUP_TAG_BYTES` (128) and `MIN_WAKEUP_DELAY` (1s).

#### The outbound half is a host function, not a wire variant

This is the asymmetry that matters, and it is deliberate.

A delegate's outbound messages are serialized as **one batch** and decoded whole
by the host. An outbound variant the host does not recognize therefore fails the
**entire batch** — so a delegate built against this release, returning
`[ApplicationMessage(reply), ScheduleWakeup{..}]` to a current-release node,
would have **the reply discarded along with the wakeup**, and the user's action
would silently do nothing. That is the direction ordinary rollout produces every
time, because stdlib ships before core by policy.

A host function fails the other way: an unimported function fails at
**instantiation**, with a named missing import — loudly, once, at load, rather
than silently and per message.

`WakeupFired` stays an inbound variant because that direction has no equivalent
hazard: a delegate that cannot schedule never receives one. The rule this
follows is in `WIRE-FORMAT.md` — prefer a host function where the answer is
synchronous, and add an inbound variant only where the host sends it strictly in
reply to something an older delegate cannot have sent.

#### `after` is a delay, not a deadline

The host measures it from when it receives the call. A delay needs no clock on
the delegate side, and if absolute scheduling is ever wanted it is `target - now`
in terms of this same argument — so nothing is foreclosed. The guarantee is
"not before"; nothing promises precision.

`schedule_wakeup` **clamps `after` up to `MIN_WAKEUP_DELAY` itself**, so
`Duration::ZERO` is a one-second delay rather than a tight wake loop — a delegate
re-arming inside its own handler would otherwise spin the node.

`tag` is capped at `MAX_WAKEUP_TAG_BYTES`, applied before the host call.

**Both of those are fail-fast convenience for well-behaved callers, not bounds.**
`__frnt__delegate__schedule_wakeup` is an ordinary WASM import: a delegate can
declare its own `extern "C"` block and pass a 10 MB tag, or a zero delay, without
ever constructing a `DelegateCtx`. The guest controls its own imports, so no
guest-side check can bound what the host receives. **Only the host can enforce
either, and no host does yet** — freenet-core#3972. The same is true of the
per-delegate cap on how many wakeups may be pending, which is an obligation on
#3972 and not something that exists today.

That last point matters for reading the tag cap's rationale: a size cap is needed
*in addition to* a count cap, and neither is in place yet.

#### `WakeupFired` carries no context, and the cache explains why

freenet-core's delegate context cache is keyed **per delegate**, not per
conversation, and prunes after 10 minutes. Any wakeup worth scheduling outlives
that, so the context that existed at scheduling time is gone; and if a live
context happens to exist from another in-flight exchange, it belongs to that
exchange. There is no coherent value to put in the field. State that must
survive a wakeup belongs in the delegate's secrets.

#### Durability is a requirement on the host, and is unimplemented

A week-long delay is only useful if pending wakeups survive a node restart.
**No host does this today**; freenet-core#3972 must implement it, and nothing in
this crate can make it true. Stated as an obligation rather than a guarantee
because the precedent runs the other way — `DELEGATE_SUBSCRIPTIONS`, the one
comparable piece of per-delegate host state, is in-memory and a restart discards
it entirely.

#### Compatibility

`WakeupFired` is **appended at tag 9**, behind the unsubscribe pair at tag 8, so
no existing variant's bincode tag moves and every message a deployed delegate
already understood still decodes. `inbound_wakeup_fired_wire_format_is_stable`
pins its tag and full byte layout.

The two directions are not symmetric:

- **Old delegate -> new host**: safe, and now safe by construction rather than
  by convention — the scheduling half is a host import, so an older delegate
  simply does not import it. There is no outbound wire variant to mis-decode,
  which is the whole point of the conversion above.
- **New host -> old delegate**: `WakeupFired` at a tag an older delegate does not
  know is a **hard bincode decode error**, not a skipped message. It is safe only
  because the host sends it solely to a delegate that scheduled one, and a
  delegate that cannot import `schedule_wakeup` cannot have scheduled. That
  opt-in-by-construction property is a **requirement on freenet-core#3972**, not
  a property of the wire format.
- The host function itself is additive both ways: a delegate that does not import
  it is unaffected, and one that does fails to **instantiate** on too old a node
  with a named missing-import error.

### TypeScript SDK 0.4.0 — Breaking (npm package `@freenetorg/freenet-stdlib`)

The npm package is versioned separately from the Rust crate. This release
changes runtime behavior for existing callers, so on a 0.x line it takes a
minor bump: **0.3.0 -> 0.4.0**, not 0.3.1.

Upgrading from npm: 0.3.0 and earlier matched responses to requests by *arrival
order alone*, with no correlation of any kind, so concurrent requests for
different contracts could resolve into each other's promises. That is what this
release fixes. Applications that serialised their requests to work around it can
stop doing so **for requests on different contracts**; see "Known limitation"
below before relaxing it for concurrent requests on the *same* contract.

- **Host responses are now correlated to requests by contract key.**
  `FreenetWsApi` previously resolved the *oldest* pending request of a type
  with whatever response arrived, with no correlation at all. Two concurrent
  `get()`s for different contracts whose answers came back out of order
  therefore resolved into each other's promises — one contract's state
  delivered to the other's caller, silently. This is reachable in practice, not
  theoretical: freenet-core drives each contract operation on its own task and
  publishes results as they complete, so responses arrive in completion order,
  not request order.

  Every `ContractResponse` carries the contract key (or, for `NotFound`, the
  instance id), so requests now record the key they expect back and are matched
  on it. A response that matches no pending request is dropped rather than
  mis-delivered; the `ResponseHandler` callbacks still see it, so the legacy
  callback API is unchanged.

  One response settles *every* pending request for its key. Concurrent requests
  for one contract are indistinguishable — the wire carries no request id — and
  the node coalesces byte-identical concurrent UPDATEs into a single
  transaction, emitting one result for both, so settling only the oldest would
  strand the rest until the 30s timeout.

- **`subscribe()` now waits for the host's confirmation.** It previously
  returned a `Promise<void>` that resolved as soon as the request was *sent*,
  and could never reject — a refused subscription (a subscriber-limit rejection,
  for instance) left the awaited promise silently resolved. It now resolves on
  `SubscribeResponse { subscribed: true }` and rejects on `subscribed: false`,
  on a host error naming the contract, on connection close, or after
  `REQUEST_TIMEOUT_MS`. **Callers who `await subscribe()` see behavior change**:
  the call now blocks until the host answers, and can throw where it previously
  could not. Fire-and-forget callers should add a rejection handler.

- **A host error no longer fails every in-flight request.** Any single error
  previously rejected every pending get, put and update across all contracts.
  Errors are now scoped to the requests whose contract key the error message
  names. An error naming no pending contract still fails everything, since it
  may be connection-wide and must not leave callers waiting out the timeout.

#### Known limitation: two requests for the SAME contract key

Correlation is by contract key, because the key is the only identifying field a
`ContractResponse` carries. Two requests for the *same* key are therefore
indistinguishable, and one case remains open, reported as
[#96](https://github.com/freenet/freenet-stdlib/issues/96):

Giving up on a request locally does not stop the node working on it — the SDK
sends nothing to cancel the operation — so a request that hit
`REQUEST_TIMEOUT_MS` can still be answered afterwards. If the caller has retried
the same contract by then, that late answer matches the retry exactly and
settles it. The retry resolves with a result fetched for a request its caller
already abandoned, and its own answer is later dropped against an empty queue.
Mostly this means staler state for the right contract, but not always: a retry
issued with `fetchContract: true` can be settled by an earlier response that
carries no contract.

**This release does not fix that, deliberately.** A client-side fence was
attempted and withdrawn: with no request id on the wire, the SDK cannot tell a
late answer from the retry's own answer, so any rule that drops "the next
response for this key" is as likely to drop the retry's answer as the ghost's.
Doing so hangs that retry until its own timeout, which mints another
indistinguishable case — a self-sustaining chain of spurious timeouts against a
contract the node is serving correctly. That is a worse failure than the
mis-delivery it was meant to prevent. The evidence is on
[#105](https://github.com/freenet/freenet-stdlib/pull/105).

The real fix is a client-generated request id echoed in every terminal response,
which makes correlation exact and this whole class of problem unreachable. That
is a wire-protocol change spanning freenet-core, tracked in
[#106](https://github.com/freenet/freenet-stdlib/issues/106).

**Until then**, an application that issues concurrent requests for the same
contract key, or retries one after a timeout, should treat a response as
"an answer for this contract" rather than "the answer to this call": re-check
whatever the result is used for, and prefer idempotent retries. Requests for
*different* contracts are correlated correctly and need no such care.

## [0.9.0] - 2026-08-05

### Breaking (next release must be 0.9.0, not a patch)
- **`DelegateRequest::RegisterDelegateWithPredecessors`** removed (added in
  0.8.4). freenet-core's node-side handler for this request was disabled in
  freenet-core#5199 (tracking issue freenet-core#5198): its `origin_contract`
  authorization gate — meant to confirm the registering web-app actually owns
  the predecessor delegate before copying its secrets — is forgeable by any
  HTTP client, letting an attacker who knows a target app's public contract id
  register a delegate that names the target's real delegate as predecessor
  and receive its `Local`-scope secrets.

  No known client ever constructed or sent this variant on the wire — River,
  ghostkeys, and Atlas each carry their own client-driven secret/state
  continuity mechanism instead — so removing it changes no deployed runtime
  behavior. It IS still referenced by name in freenet-core's own source
  (match arms plus the #5198 regression tests, which construct the variant
  directly to prove the vulnerability is closed); those references, and what
  replaces the regression coverage, must be addressed together when
  freenet-core's `freenet-stdlib` dependency is next bumped past this
  version — tracked in freenet-core#5201. Removing a public enum variant is
  source-breaking for any external code that names or constructs it (even
  though the enum is `#[non_exhaustive]`, which only protects an exhaustive
  *match*, not a constructor), so this requires a semver-minor release
  (0.9.0), not a patch — a plain `0.8.6` would surprise anyone whose
  `Cargo.toml` pins `"0.8"` and picks it up via `cargo update`.

  It was appended as the last variant of `DelegateRequest` specifically so
  this removal doesn't reassign any other variant's bincode tag —
  `ApplicationMessages` (0), `RegisterDelegate` (1), and
  `UnregisterDelegate` (2) are unaffected.

## [0.8.5] - 2026-07-27

### Fixed
- **Related-contract decoding no longer panics on well-formed requests.**
  `RelatedStateUpdate.related_to`, `RelatedDeltaUpdate.related_to`,
  `RelatedStateAndDeltaUpdate.related_to` and `RelatedContract.instance_id`
  were decoded with `ContractInstanceId::from_bytes(..).unwrap()`. That
  function is a **base58 string decoder**, and the wire carries the id as 32
  raw bytes. This was not an edge case: a random 32-byte id essentially never
  consists solely of base58 characters (the alphabet is 58 of 256 byte values,
  so the odds are about 2e-21), so *every* FlatBuffers UPDATE carrying a
  related update, and every PUT carrying a related contract, panicked the
  client's connection task. The PUT case stayed hidden because the loop body
  only runs on a non-empty vector and the TypeScript suite's fixture passes an
  empty one.

  Stated plainly, because it is not purely a panic fix: those four fields are
  now **raw-bytes-only**. The old decoder did accept base58 *text* there (that
  is the one input base58 decoding handles), so a client that worked around the
  panic by sending text at exactly those fields is rejected now. Raw bytes is
  what the schema type carries everywhere else, including `ContractKey.instance`
  in the same request.

- **Four more length-unchecked `(required)` fields no longer panic.**
  `DelegateKey.key`, `SecretsId.hash`, `RegisterDelegate.cipher` and
  `RegisterDelegate.nonce` were read with `copy_from_slice` or
  `try_from(..).unwrap()` into fixed-size arrays. The flatbuffers verifier
  checks that a `(required)` vector is PRESENT, not that it is the right
  LENGTH, so any client could send a short one and take down its connection
  task. `DelegateKey` is on the normal delegate path, and the TypeScript SDK
  exports it as the raw generated type with no length validation.

- **Four union discriminants no longer hit `unreachable!()`.** `ContractType`,
  `DelegateType`, `UpdateDataType` and `InboundDelegateMsgType` were decoded
  with `unreachable!()` on an unrecognized discriminant, but every generated
  union verifier ends in `_ => Ok(())`, so any discriminant a client sets
  reaches the decoder's match. All four now return a per-request error,
  matching what `ContractRequestType` and `DelegateRequestType` already did;
  those two, plus `ClientRequestType`, now share the same error shape and all
  report the offending value.

  A single test sweeps all 256 discriminants of all seven unions currently on
  the decode path, and a source-scrape test fails CI if a new decoder
  reintroduces either shape.

- **`HostResponse`'s three related-update variants now encode `related_to` as
  raw bytes.** They wrote `related_to.encode()` - base58 *text* - into
  `common.ContractInstanceId.data`, which every other producer and every
  consumer treats as 32 raw bytes. This is the encode half of the same bug, and
  it survived because Rust only encodes host responses while only TypeScript
  decodes them, so no round-trip test ever crossed it.

Every item above is **FlatBuffers-only**. The native (bincode) path decodes the
same Rust enums directly and never reaches `try_decode_fbs`, and first-party
tooling uses `encodingProtocol=native` — which is why this class went unnoticed
and why it lands on third-party and browser clients.

- **`ContractKey::try_decode_fbs` no longer double-hashes the code hash.** The
  wire `code` field carries the already-computed 32-byte code hash, but the
  decoder passed it to `CodeHash::from_code`: the *hashing* constructor -
  producing `BLAKE3(BLAKE3(wasm))`, a key that never matches the store. Every
  FlatBuffers `UpdateRequest` failed as a result, which the client surfaced as
  a 30-second timeout rather than an error. GET and SUBSCRIBE were unaffected
  because their request variants carry only an instance id and never decode
  `code`. The regression dates to `844880e` (Nov 2023), which changed a
  pass-through `CodeHash::new` into `from_code`. Blast radius was FlatBuffers
  clients, the TypeScript SDK's default, so browser apps: the audience least
  able to diagnose it.

- **A wrong-length `instance` no longer panics the connection task.**
  `instance`/`data` are `(required)` in the schema, but the flatbuffers
  verifier checks that a required vector is present, not that it is the right
  length. An 8-byte instance passed verification and then hit a
  `try_into().unwrap()`, panicking with `TryFromSliceError`; nothing catches
  unwind on that path, so a malformed message from any peer killed that
  client's connection task. The `ContractKey.instance` field is now
  length-checked at all three sites that decode it (UPDATE, GET, SUBSCRIBE).

  That entry covered the `ContractKey` fields only; the rest of the same class
  elsewhere on the decode path - including `UpdateData`'s `Related*` variants -
  is fixed by the entries above, closing freenet-core#4996.

### Deprecated
- **`ContractInstanceId::from_bytes` is renamed to
  `ContractInstanceId::from_base58`.** It parses base58 *text*, not raw bytes;
  the old name and its "build from the binary representation" doc are what
  caused the four decode sites above to feed it raw wire bytes. `from_bytes`
  remains as a delegating alias, so the rename is not a breaking change, but it
  now warns. Use `ContractInstanceId::new` for raw bytes you already hold.

### Compatibility
- **A `ContractKey` whose `code` field is absent or not exactly 32 bytes is now
  rejected at decode.** This is a hard rejection of a shape `common.fbs`
  permits (`code` is not `(required)`) and that the TypeScript SDK actually
  emits: `ContractKey.fromInstanceId(...)` produces a present-but-zero-length
  vector, and the SDK's own test suite builds an `UpdateRequest` that way.

  **No working client regresses.** Such an UPDATE has never succeeded. The node
  gates an UPDATE on already holding the contract's code blob and probes for it
  by code hash; an UPDATE supplies no contract code, so a zero-length `code`
  hashed to `BLAKE3("")` and failed at that gate. What changes is *where* and
  *how* it fails: previously a 30-second timeout or an opaque
  `"missing contract: <key>"` pointing at the node, now an immediate
  `ContractKey.code must be the 32-byte contract code hash; got 0 bytes...`
  naming the field and the remedy.

  The real fix is for the node to resolve the code hash from the instance id,
  as GET and SUBSCRIBE already do via `code_hash_from_id`: tracked in
  freenet-core#4978. Until then, build keys with both parts:
  `new ContractKey(instance, code)` rather than
  `ContractKey.fromInstanceId(...)`.

## [0.8.4] - 2026-07-21

### Added
- **`DelegateRequest::RegisterDelegateWithPredecessors`** — a new client
  request variant for registering a delegate while requesting a one-shot,
  node-side copy-forward of the LOCAL-scope secrets belonging to one or more
  retired delegate generations (`predecessors: Vec<DelegateKey>`) into the new
  delegate's namespace. This is the wire primitive for consent-gated,
  one-click delegate migration (freenet-core#4117, freenet-core#2776): the
  node copies already-sealed secret bytes only, performing no execution of any
  old delegate WASM. The copy-forward is best-effort over unknown
  predecessors and idempotent per `(predecessor -> successor)` pair. `cipher`
  and `nonce` mirror `RegisterDelegate` for field-shape parity and are ignored
  by the node (as they have been since freenet-core#4140).

  The variant is **appended last** (bincode tag `3`, one past
  `UnregisterDelegate`), so the encodings of `ApplicationMessages`,
  `RegisterDelegate`, and `UnregisterDelegate` are byte-for-byte unchanged and
  older clients keep working. New wire-format pin tests freeze the complete
  bincode byte vector of all four variants (the three pre-existing ones
  anchored to the shipped `0.8.3` format) to guard against a future reorder or
  nested-encoding change. The flatbuffers (`EncodingProtocol::Flatbuffers`)
  client path is intentionally not extended; the Rust consumers of this feature
  use the bincode `Native` path.

### Fixed
- **The flatbuffers decode path no longer panics on an unknown union
  discriminant.** Both `DelegateRequest::try_decode_fbs` and
  `ContractRequest::try_decode_fbs` matched their generated union type with an
  `unreachable!()` catch-all, but it IS reachable: the generated verifier
  accepts any discriminant it doesn't recognize (`_ => Ok(())`), and the union
  type field is a raw `u8` a client can set to any value, so a crafted request
  reached the catch-all and took down the connection handler. Both now return a
  clean per-request `DeserializationError` naming the unknown discriminant.

## [0.8.3] - 2026-07-10

### Fixed
- **WASM `WebApi` leaked every inbound WebSocket message for the life of
  the tab.** `WebApi::start`'s `onmessage` handler decoded each incoming
  Blob with a per-message `FileReader` whose `onloadend` closure was
  `forget()`-leaked; the leaked closure pinned the `FileReader`, and
  `FileReader.result` pinned the full decoded payload, so every inbound
  message's bytes were retained forever. Long-lived consumers (River)
  grew to multi-GB tab memory in both Chrome and Firefox. The socket now
  sets `binaryType = "arraybuffer"` and decodes `e.data()` synchronously
  in `onmessage`, removing the Blob → `FileReader` async hop entirely, so
  there is no per-message closure to leak and no `FileReader` to pin
  payloads. Same wire format, same `HostResult` dispatch, same streaming
  reassembly path — only the frame-decode transport changed. A non-binary
  frame now reports a connection error through the normal error handler
  instead of crashing on an unchecked cast. See
  freenet/freenet-core#4746.
- **`BorrowMutError` → WASM abort on any malformed or duplicate stream
  chunk.** The `receive_chunk` `borrow_mut()` in the reassembly `match`
  scrutinee lived until the end of the `match`, so the error arm's
  `remove_stream` re-borrow panicked (`BorrowMutError`, aborting the WASM
  instance) on any malformed or duplicate stream chunk. The borrow is now
  hoisted out of the scrutinee. `binaryType` is also set before the
  handlers are installed so the ordering is self-evidently safe rather
  than relying on `start()` being synchronous. Pre-existing on `main`,
  surfaced by PR review.

## [0.8.0]

### Fixed
- `CodeHash::encode` no longer lowercases its Base58 output. The
  BITCOIN alphabet is case-sensitive, so lowercasing corrupted the
  bytes for any hash whose encoding contained uppercase characters and
  broke the `encode` → `ContractKey::from_params` roundtrip (which
  decodes with the same case-sensitive alphabet). `CodeHash::encode`
  now matches `ContractInstanceId::encode`,
  `ContractKey::encoded_code_hash`, and `ContractCode::hash_str`, all
  of which already preserved case. See freenet/freenet-core#4214.

## [0.7.0]

### Fixed (wire-format break in `NodeDiagnosticsResponse`)
- `NodeDiagnosticsResponse.contract_states` is now
  `HashMap<String, ContractState>` (Base58 contract id) instead of
  `HashMap<ContractKey, ContractState>`. The previous type had a
  derived `Serialize` for `ContractKey` that emitted a struct
  (`{instance, code}`), which `serde_json` rejects because JSON object
  keys must be strings — every diagnostic report from a node hosting at
  least one contract uploaded with empty `network_status`. The new key
  matches the convention every other field in this struct already uses
  (`peer_id: String`, `connected_peers: Vec<(String, String)>`,
  `ContractHostingEntry::contract_key: String`). See
  freenet/freenet-core#3987.

### Compatibility
- This is a **bidirectional bincode wire-format break** for
  `NodeDiagnosticsResponse`. Bincode encodes
  `HashMap<ContractKey, ContractState>` and
  `HashMap<String, ContractState>` as different byte sequences for the
  same logical data, so:
  - Older clients built against 0.6.x will fail to deserialize a
    `HostResponse::QueryResponse(QueryResponse::NodeDiagnostics(_))`
    payload produced by a 0.7-or-newer node.
  - Newer clients built against 0.7.0 will fail to deserialize the same
    variant produced by an older node.
  Every other variant in `HostResponse`/`QueryResponse` is unchanged;
  the `#[non_exhaustive]` enum discriminants from 0.6.0 still hold.
  Run matched versions across gateway and tooling.
- The Base58 stringification via `ContractKey::Display` drops the
  `code_hash` field that the broken derived serializer would have
  emitted alongside `instance`. No in-tree consumer reads `code_hash`
  from this map; future consumers that need it will need a separate
  field.
- Known affected consumer sites that need source updates when
  freenet-core bumps to a release including this stdlib:
  - `crates/core/src/node/network_bridge/p2p_protoc.rs:1900,1916`
    (producer-side: `.insert(contract_key, ...)` becomes
    `.insert(contract_key.to_string(), ...)`)
  - `crates/fdev/src/diagnostics.rs:158-170` (consumer-side: already
    iterates and calls `.to_string()` on the key — source-compatible,
    no change required)
  - `crates/core/src/bin/commands/report.rs::diagnostics_to_json`
    (the workaround merged in freenet/freenet-core#3989 — `.to_string()`
    on `String` is a no-op, so still correct, but the helper becomes
    redundant and can be simplified to a plain
    `serde_json::to_string_pretty(&diag)`)
  - `freenet-test-network/src/network.rs:1093` (out-of-tree consumer:
    map lookup keyed by `ContractKey` needs `.to_string()`)
- Added a `serde_json` round-trip regression test in stdlib for
  `NodeDiagnosticsResponse` (every field populated) to prevent the
  same class of bug from reappearing — any future struct field whose
  key type does not serialize as a string would break this test at
  the source.

## [0.6.0] - 2026-04-13

### Changed (source-level breaking, wire-compatible)
- Added `#[non_exhaustive]` to five wire-boundary enums so future variants
  can be added without a source-level break for downstream consumers that
  match exhaustively:
  - `delegate_interface::InboundDelegateMsg` (companion to the already-
    `non_exhaustive` `OutboundDelegateMsg`)
  - `contract_interface::update::UpdateData`
  - `delegate_interface::DelegateError`
  - `contract_interface::error::ContractError`
  - `versioning::APIVersion`
  Downstream `match` sites must now include a wildcard arm.

### Added
- Wire-format pin tests for `InboundDelegateMsg::ApplicationMessage` and
  `UpdateData::{State, Delta}`. These lock the bincode variant tags so that
  a refactor which reorders variants fails loudly at test time rather than
  silently corrupting in-flight messages to deployed contracts/delegates.

### Compatibility
- `#[non_exhaustive]` is a source-level change only. It does not affect
  bincode discriminants, serde `Serialize`/`Deserialize` impls, byte layout,
  or the wire format. Deployed contracts and delegates compiled against any
  previous 0.x stdlib continue to deserialize identically. This bump is
  minor-breaking (0.5.0 → 0.6.0) only because downstream Rust code that
  pattern-matches these enums exhaustively must add a wildcard arm to
  compile against 0.6.

## [0.5.0] - 2026-04-13

### Added
- `MessageOrigin::Delegate(DelegateKey)` variant so the runtime can attest the
  caller's identity for delegate-to-delegate `SendDelegateMessage` calls.
  Previously the receiver got `origin = None` and could not learn which
  delegate invoked it. (freenet/freenet-core#3860)

### Changed
- `MessageOrigin` is now `#[non_exhaustive]`. Source code matching on it must
  add a wildcard arm; this is a one-time source break, not a wire-format
  break — bincode discriminants for existing variants are unchanged, so
  deployed delegate WASM continues to deserialize `WebApp(..)` and `None`
  origins identically.

### Compatibility
- Wire format for `MessageOrigin::WebApp(..)` is byte-identical to 0.4.x.
- Deployed delegates only break if they start receiving inter-delegate calls
  carrying the new `Delegate(..)` variant, which no production delegate
  exercises today. Rebuild against 0.5.x is only required for delegates that
  will participate in delegate-to-delegate messaging.

## [0.1.14] - 2025-09-04

### Changed
- Updated `tokio-tungstenite` from 0.26.1 to 0.27.0
- Updated `rand` from 0.8 to 0.9 (dev dependency)
- Fixed `from_entropy()` to use `from_os_rng()` for rand 0.9 compatibility

### Note
- [AI-assisted debugging and comment]
- This release updates dependencies to support freenet-core dependency updates

## [0.1.9] - 2025-06-19

### Added
- NodeQuery enum with ConnectedPeers and SubscriptionInfo variants
- SubscriptionInfo struct for tracking contract subscriptions
- NetworkDebugInfo struct for network debugging information
- QueryResponse::NetworkDebug variant for debugging responses

### Note
- These APIs were present in 0.1.7 but missing from main branch
- This release combines the panic fix from 0.1.8 with the missing APIs from 0.1.7

## [0.1.8] - 2025-06-19

### Fixed
- Fixed panic in `APIVersion::from_u64()` when encountering unsupported version numbers
  - Now returns proper error instead of panicking
  - Prevents server crashes when loading contracts with invalid version data
  - Critical fix for River invitation bug where requests would hang indefinitely

### Changed
- `APIVersion::from_u64()` now returns `Result<Self, VersionError>` instead of `Self`
- Added `VersionError` enum for better error handling

## [0.1.7] - Previous release