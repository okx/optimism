package derive

import (
	"bytes"
	"context"
	"fmt"
	"sync"

	"github.com/ethereum-optimism/optimism/op-node/rollup"
	"github.com/ethereum/go-ethereum/core/types"
)

// MaxSpanCompressionWorkers limits concurrent snapshots and private encoders.
const MaxSpanCompressionWorkers = 8

// SpanCompressionStats counts complete prefix compressions, including retries
// for rollback. Wasted counts speculative results the serial path would skip.
type SpanCompressionStats struct {
	Calls, InputBytes, Wasted, WastedBytes uint64
}

func (s *SpanCompressionStats) record(size int) {
	s.Calls++
	s.InputBytes += uint64(size)
}

func (co *SpanChannelOut) CompressionStats() SpanCompressionStats { return co.stats }

type prefixResult struct {
	data []byte
	err  error
	used bool
}

func compressPrefix(algo CompressionAlgo, input []byte) ([]byte, error) {
	enc, err := NewChannelCompressor(algo)
	if err != nil {
		return nil, err
	}
	if _, err = enc.Write(input); err != nil {
		return nil, err
	}
	if err = enc.Close(); err != nil {
		return nil, err
	}
	return enc.GetCompressed().Bytes(), nil
}

// TestWithSpanCompressionBarrier lets publisher tests hold workers inside
// the compression window without replacing the real encoder.
func TestWithSpanCompressionBarrier(wait func()) SpanChannelOutOption {
	return func(co *SpanChannelOut) {
		co.compressPrefix = func(algo CompressionAlgo, input []byte) ([]byte, error) {
			wait()
			return compressPrefix(algo, input)
		}
	}
}

// AddBlocks prepares one bounded window. The returned infos cover only the
// accepted prefix, including on a channel-full error. Discard the channel on
// other errors, as speculative span mutations cannot be undone.
func (co *SpanChannelOut) AddBlocks(ctx context.Context, cfg *rollup.Config, blocks []*types.Block) ([]*L1BlockInfo, error) {
	if len(blocks) == 0 || len(blocks) > MaxSpanCompressionWorkers {
		return nil, fmt.Errorf("invalid span compression window %d", len(blocks))
	}
	if co.closed {
		return nil, ErrChannelOutAlreadyClosed
	}
	if co.full != nil {
		return nil, co.full
	}

	type candidate struct {
		rlp    [2]*bytes.Buffer
		index  int
		limit  uint64
		first  bool
		info   *L1BlockInfo
		err    error
		result *prefixResult
	}
	candidates := make([]candidate, len(blocks))
	// Only this goroutine mutates spanBatch. A speculative suffix can survive
	// only on a terminal channel, whose frames use the selected RLP prefix.
	producer := *co
	var group sync.WaitGroup
	for i, block := range blocks {
		c := &candidates[i]
		if ctx.Err() != nil {
			break
		}
		batch, info, err := BlockToSingularBatch(cfg, block)
		if err != nil {
			c.err = fmt.Errorf("converting block to batch: %w", err)
			break
		}
		if i > 0 {
			// The old inactive buffer may still be read by a worker or needed
			// for rollback. Preserve sealed spans without rewriting that buffer.
			buf := new(bytes.Buffer)
			buf.Write(producer.activeRLP().Bytes()[:producer.sealedRLPBytes])
			producer.rlp[1-producer.rlpIndex] = buf
		}
		if c.err = producer.encodeBatch(batch, info.SequenceNumber); c.err != nil {
			break
		}
		c.info = info
		c.limit = co.chainSpec.MaxRLPBytesPerChannel(batch.Timestamp)
		c.first = producer.firstBlock()
		c.rlp, c.index = producer.rlp, producer.rlpIndex
		input := producer.activeRLP().Bytes()
		if uint64(len(input)) > c.limit {
			break
		}
		// Do not speculate while the serial growth check can skip this prefix.
		// Later candidates must recheck against the actual preceding output.
		if i == 0 && !co.needsCompression(len(input)) {
			candidates = candidates[:1]
			break
		}
		c.result = new(prefixResult)
		co.stats.record(len(input))
		group.Go(func() { c.result.data, c.result.err = co.compressPrefix(co.compressionAlgo, input) })
	}
	group.Wait()
	// Count both skipped probes and the unused suffix after a boundary.
	defer func() {
		for _, c := range candidates {
			if c.result != nil && !c.result.used {
				co.stats.Wasted++
				co.stats.WastedBytes += uint64(c.rlp[c.index].Len())
			}
		}
	}()
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	co.spanBatch = producer.spanBatch
	co.sealedRLPBytes = producer.sealedRLPBytes
	accepted := make([]*L1BlockInfo, 0, len(candidates))
	for _, c := range candidates {
		if c.err != nil {
			return accepted, c.err
		}
		co.rlp, co.rlpIndex = c.rlp, c.index
		err := co.finishBatch(c.limit, c.first, c.result)
		if err != nil {
			return accepted, err
		}
		accepted = append(accepted, c.info)
		if co.full != nil {
			break
		}
	}
	return accepted, nil
}
