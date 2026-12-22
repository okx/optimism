# Batcher memory P0 changes

These changes preserve Brotli-10 and the configured frame target. They need test-machine validation before deployment.

## Bounded loading

`loadBlocksIntoState` loads at most 1024 blocks from the requested range per sync iteration. There is no byte or elapsed-time budget. The next poll recomputes safe pruning and the remaining range from the actual stored tip.

Large chunks still notify publishing and backpressure every 100 blocks. While the sampled range has more blocks, the publisher retains `ignoreMaxChannelDuration`, so yielding does not itself force a partial channel closed. Range errors and reorgs retain their existing handling. The count is an internal constant, not a CLI flag.

This limits newly loaded blocks per iteration, not the total number retained in memory. Blocks and channels that are not yet eligible for safe pruning can remain across iterations. Larger chunks can delay safe pruning and increase the peak heap, so the previous 32-block/32-MiB/two-second run is not a validation of this count-only configuration.

## Release drained encoding state

After all compressed bytes have been copied into frames, `SpanChannelOut.DiscardCompressor` also drops the RLP backing arrays and replaces its populated SpanBatch with an empty batch retaining chain metadata. Cached input size, channel ID, full status and saved frames remain available. An early discard request is ignored, repeated discard is safe, and Reset recreates the compressor. Both normal and forced channel output use the manager's shared close/output/cleanup path.

The original blocks and frames remain for channel rebuilding and transaction retry. This does not bound the entire process heap or fix an upstream/downstream throughput imbalance.

## Validation on the test machine

Run from the repository root after dependencies and the superchain bundle have been prepared as for the existing batcher build.

```bash
go test ./op-node/rollup/derive ./op-batcher/batcher -count=1
```

Focused checks are `TestLoadBlocksYieldsForSafePruning`, `TestSpanChannelDiscardEncodingState`, the existing `TestChannelManagerGC`, and `TestChannelManager_TxData_ForcePublish`. The new encoding test compares frame bytes before discard, checks metadata and draining after discard, observes collection while the channel-out stays alive, and checks Reset reuse for Zlib and Brotli-10.

For the devnet comparison, keep transaction selection, offered rate, compression, DA limits and observation settings fixed. Record actual successful TPS, channel depth, prune intervals, post-GC heap, RSS and blobs per million successful transactions. Compare windows at similar retained queue depths as well as elapsed time. A reduced peak with increasing unsafe/safe distance is not sufficient to establish sustained capacity. Observe EL resources after load stops as well.

No local compilation or tests were run. The test machine passed both affected packages and built the earlier P0 revision b131d76aaf. That revision used 32 blocks / 32 MiB / two seconds. Its ERC20 run showed low post-GC heap and RSS while the safe gap still grew. The final 1024-block count-only configuration and this main-based branch have not yet been compiled, tested, or pressure-tested.
