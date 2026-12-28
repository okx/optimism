# Wait for blob transaction nonce gaps

The experimental `--txmgr.wait-for-nonce-gap` flag prevents a nonce-too-high rejection from consuming the transaction manager retry budget. It defaults to false. Other error handling and nonce allocation remain unchanged.

A blob pool can reject a higher nonce until preceding transactions reach the pool. The SmartWallet devnet run exhibited a progressing gap frontier while a later transaction exhausted its ten retries. Its failure canceled the shared queue context, including preceding submissions. Retrying canceled channel data then coincided with nonce replacement conflicts and channel-frame mismatch warnings.

Use the opt-in flag to isolate this failure trigger. The transaction manager retries the same signed transaction at the existing retry interval and keeps waiting for its predecessors. Receipt queries and confirmations remain concurrent. With a nonzero `--txmgr.send-timeout`, that timeout bounds waiting. With the default zero timeout, the send context or service shutdown must cancel a permanently unresolved gap. This can stall the bounded sending queue, which requires operational monitoring.

```sh
--txmgr.wait-for-nonce-gap=true
```

The environment variable for op-batcher is `OP_BATCHER_TXMGR_WAIT_FOR_NONCE_GAP=true`.

The queue regression uses lightweight transactions through the real Queue and SendAsync paths. The fake pool delays admission of the first transaction until the second has received more gap rejections than the configured retry budget. The original loop fails the second transaction and cancels the queue. The opt-in loop allows both to complete. A separate test covers real six-plus-three blob transactions, preparing their KZG proofs before starting the admission deadline. This keeps proof-generation cost outside the queue timing assertions. Additional tests cover parent cancellation, send timeout, CLI parsing and the unchanged default retry limit.

```sh
go test ./op-service/txmgr ./op-batcher/batcher ./op-batcher/flags
go test -race ./op-service/txmgr \
  -run 'TestQueueWaitForNonceGap|TestWaitForNonceGap|TestTxMgrRetryOnError'
```

This change does not serialize first broadcasts, reconcile already pending nonces after unrelated failures, or change channel frame recovery. It does not establish sustainable DA throughput at 200 UserOperations/s. Those require live devnet validation. An already disrupted L1 pool can retain transactions from the previous process, so a restart alone does not provide a clean capacity baseline.

For validation, first check that an extended no-gap rejection no longer causes the ten-retry group abort. Record gap frontier progress, successful publications, pending counts and channel assembly warnings. After recovery, compare both public-key placement cases using the same batcher revision and flag settings. Preserve span batches, Brotli-10 and the six-frame target. Include CPU time, L1 blob usage, and safe progress when interpreting capacity.
