package derive

import (
	"context"
	"errors"
	"fmt"
	"math/big"

	"github.com/ethereum-optimism/optimism/op-node/rollup"
	"github.com/ethereum/go-ethereum/core/types"
)

// Bound both the speculative work and the number of sequential probes needed
// after a sudden change in compressibility.
const maxProbeBlocks = 16

// ProbeBlockLimit suggests how many pending blocks to try together. Start
// from a finalized prefix and stay within one open span. Ordinary channels
// keep the raw-growth shortcut until there is evidence of high compression.
func (co *SpanChannelOut) ProbeBlockLimit() int {
	if !co.compressedActive || co.full != nil || co.closed || co.compressor.Len()*4 >= co.lastCompressedRLPSize {
		return 1
	}
	size := co.compressor.Len()
	// The first sample includes the dictionary warm-up. Subsequent samples
	// use marginal growth and leave 20% of the remaining space as headroom.
	growth := co.probeGrowth
	if growth <= 0 {
		growth = max(size, 1)
	}
	capacity := (co.target - uint64(size)) / uint64(growth)
	n := int(min(uint64(maxProbeBlocks), capacity-capacity/5))
	if co.maxBlocksPerSpanBatch > 0 {
		n = min(n, co.maxBlocksPerSpanBatch-co.spanBatch.GetBlockCount())
	}
	return max(n, 1)
}

type probeBlock struct {
	batch *SingularBatch
	seq   uint64
}

// AddBlockGroup returns the accepted prefix, including on a channel-full
// error. The caller owns the remaining suffix. Other errors invalidate the
// unpublished encoder, as with AddBlock.
func (co *SpanChannelOut) AddBlockGroup(ctx context.Context, cfg *rollup.Config, blocks []*types.Block) ([]*L1BlockInfo, error) {
	if len(blocks) < 2 || len(blocks) > co.ProbeBlockLimit() {
		return nil, fmt.Errorf("invalid span probe group of %d blocks", len(blocks))
	}
	group := make([]probeBlock, len(blocks))
	infos := make([]*L1BlockInfo, len(blocks))
	for i, block := range blocks {
		if err := ctx.Err(); err != nil {
			return nil, err
		}
		batch, info, err := BlockToSingularBatch(cfg, block)
		if err != nil {
			return nil, fmt.Errorf("converting block to batch: %w", err)
		}
		group[i] = probeBlock{batch, info.SequenceNumber}
		infos[i] = info
	}
	n, err := co.addProbeGroup(ctx, group)
	return infos[:n], err
}

// Span appends only extend slices and mutate bitsets. Save the slice
// headers and copy the bitsets, leaving all existing payloads in place.
// finishSpan keeps the preceding RLP and compressor output in its caches.
func (b *SpanBatch) checkpoint() *SpanBatch {
	prev := *b
	prev.originBits = new(big.Int).Set(b.originBits)
	txs := *b.sbtxs
	txs.contractCreationBits = new(big.Int).Set(txs.contractCreationBits)
	txs.yParityBits = new(big.Int).Set(txs.yParityBits)
	txs.protectedBits = new(big.Int).Set(txs.protectedBits)
	prev.sbtxs = &txs
	return &prev
}

func (co *SpanChannelOut) addProbeGroup(ctx context.Context, group []probeBlock) (int, error) {
	before := co.compressor.Len()
	checkpoint := co.spanBatch.checkpoint()
	// Do not apply a later fork's larger channel limit to earlier blocks.
	last := group[len(group)-1].batch.Timestamp
	if co.chainSpec.MaxRLPBytesPerChannel(group[0].batch.Timestamp) == co.chainSpec.MaxRLPBytesPerChannel(last) {
		for _, b := range group {
			if err := ctx.Err(); err != nil {
				return 0, err
			}
			if err := co.spanBatch.AppendSingularBatch(b.batch, b.seq); err != nil {
				return 0, err
			}
		}
		err := co.finishSpan(last, true)
		if err == nil {
			co.probeGrowth = max(1, (co.compressor.Len()-before)/len(group))
			return len(group), nil
		}
		if !errors.Is(err, ErrCompressorFull) && !errors.Is(err, ErrTooManyRLPBytes) {
			return 0, err
		}
		co.spanBatch = checkpoint
		co.full = nil
	}

	// Compressed sizes need not be monotone. Replay in order from the last
	// exact checkpoint, stopping at the first rejected or exact-fit prefix.
	for i, b := range group {
		if err := ctx.Err(); err != nil {
			return 0, err
		}
		previous := co.spanBatch.checkpoint()
		if err := co.spanBatch.AppendSingularBatch(b.batch, b.seq); err != nil {
			return 0, err
		}
		if err := co.finishSpan(b.batch.Timestamp, true); err != nil {
			co.spanBatch = previous
			return i, err
		}
		if co.full != nil {
			return i + 1, nil
		}
	}
	return len(group), nil
}
