# Ordered initial publication experiment

`--txmgr.ordered-publication` is an opt-in experiment for the SmartWallet devnet
nonce-gap investigation. It defaults to false. The environment variable for
op-batcher is `OP_BATCHER_TXMGR_ORDERED_PUBLICATION=true`.

With the flag enabled, one caller at a time prepares a new transaction and
retries its initial publication. That caller releases its turn when the RPC
accepts the transaction, including an already-known result recognized by the
existing transaction manager. The next caller can then prepare and publish its
transaction. Neither caller waits for its predecessor's receipt or confirmation
depth before publishing. Receipt queries, rebroadcasts, and fee replacements of
already accepted transactions remain concurrent.

The turn starts before preparation so concurrent `Send` and `SendAsync` callers
allocate nonces in publication order. `SendAsync` can therefore block before
preparation while another transaction awaits admission. A context cancellation
or configured send timeout bounds that wait. Preparation failures and terminal
send failures release the turn. With no send timeout, a permanently unaccepted
predecessor can block new submissions until its context is canceled.

This reuses the current preparation, publication, retry, receipt, and queue
paths. It does not hold the nonce lock across an RPC, wait for confirmation
before publishing the next nonce, shorten receipt polling, or change the
maximum number of unconfirmed sends. The flag serializes preparation too, so
its effect on proof-generation overlap must be included in live measurements.
It does not coordinate independent processes using the same sending account,
repair old nonce resets, or guarantee a transaction remains in the pool after
acceptance. Later rejections can still occur after eviction or a reorganization.

## Controlled devnet comparison

Use the existing nonce-gap-wait revision as the control. First run the candidate
build with ordered publication disabled if a same-build control is needed.
Keep the storage-public-key manifest, two-frame target, Brotli-10, span batch,
100 UserOperations/s, four confirmations, and `max-pending-tx=40` unchanged.
Change only the ordered-publication flag for a 15-minute load and a five-minute
recovery observation. Keep `--txmgr.wait-for-nonce-gap=true` in both runs.

Compare the same load window, excluding the first three minutes. Group fee
replacement hashes by nonce. Record nonce-gap rejections, first-send-to-admission
latency, receipt-confirmation latency, safe progress, CPU, and the final operation
counts. Acceptance in a fake pool does not establish improved devnet throughput.
The expected mechanism is fewer speculative future-nonce sends, not increased
L1 blob capacity. Return to the previous image or disable the flag to roll back.

## Local checks

Tests exercise both public sending methods, a rejected predecessor, cancellation
while waiting, preparation failure, configured send timeout, terminal send
failure, and the real bounded queue. Queue tests withhold mining until both
transactions have reached the backend. This proves that confirmation remains
parallel. The blob case uses actual two-plus-one blob candidates through public
`SendAsync`, including KZG preparation, with a separate setup-sized deadline.

```sh
go test ./op-service/txmgr ./op-batcher/batcher ./op-batcher/flags
go test -race ./op-service/txmgr \
  -run 'TestOrderedPublication|TestQueueWaitForNonceGap|TestWaitForNonceGap'
```
