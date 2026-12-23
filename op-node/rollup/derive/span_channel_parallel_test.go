package derive

import (
	"bytes"
	"context"
	"errors"
	"io"
	"math/big"
	"slices"
	"testing"
	"time"

	"github.com/ethereum-optimism/optimism/op-node/rollup"
	"github.com/ethereum/go-ethereum/core/types"
	"github.com/stretchr/testify/require"
)

func prefixBlocks(t *testing.T, n int) []*types.Block {
	blocks := make([]*types.Block, n)
	for i, batch := range compressionBatches(t, n, 2, 5476) {
		info := L1BlockInfo{BaseFee: big.NewInt(1), Number: 7, SequenceNumber: uint64(i)}
		data, err := info.marshalBinaryBedrock()
		require.NoError(t, err)
		txs := []*types.Transaction{types.NewTx(&types.DepositTx{Data: data})}
		for _, raw := range batch.Transactions {
			var tx types.Transaction
			require.NoError(t, tx.UnmarshalBinary(raw))
			txs = append(txs, &tx)
		}
		blocks[i] = types.NewBlockWithHeader(&types.Header{Number: big.NewInt(int64(i + 1)), Time: batch.Timestamp}).WithBody(types.Body{Transactions: txs})
	}
	return blocks
}

func TestParallelSpanRoundTrip(t *testing.T) {
	blocks := prefixBlocks(t, 15)
	spec := rollup.NewChainSpec(&rollupCfg)
	type channel struct {
		end    int
		frames [][]byte
	}
	publish := func(workers int, target uint64) []channel {
		var channels []channel
		for at := 0; at < len(blocks); {
			co, err := NewSpanChannelOut(target, Brotli10, spec, WithMaxBlocksPerSpanBatch(2))
			require.NoError(t, err)
			co.id = ChannelID{byte(len(channels) + 1)}
			start := at
			for at < len(blocks) && co.FullErr() == nil {
				if workers == 1 {
					_, err = co.AddBlock(&rollupCfg, blocks[at])
					if err == nil {
						at++
					}
				} else {
					var infos []*L1BlockInfo
					infos, err = co.AddBlocks(t.Context(), &rollupCfg, blocks[at:min(at+workers, len(blocks))])
					for _, info := range infos {
						require.Equal(t, uint64(at), info.SequenceNumber)
						at++
					}
				}
				if errors.Is(err, ErrCompressorFull) {
					break
				}
				require.NoError(t, err)
			}
			require.Greater(t, at, start)
			require.NoError(t, co.Close())
			ch := channel{end: at}
			var stream bytes.Buffer
			for {
				var buf bytes.Buffer
				_, err = co.OutputFrame(&buf, 173)
				ch.frames = append(ch.frames, bytes.Clone(buf.Bytes()))
				var frame Frame
				require.NoError(t, frame.UnmarshalBinary(&buf))
				stream.Write(frame.Data)
				if err == io.EOF {
					break
				}
				require.NoError(t, err)
			}
			next, err := BatchReader(&stream, spec.MaxRLPBytesPerChannel(0), true)
			require.NoError(t, err)
			decoded := start
			for {
				data, err := next()
				if err == io.EOF {
					break
				}
				require.NoError(t, err)
				span, err := DeriveSpanBatch(data, &rollupCfg)
				require.NoError(t, err)
				for j := range span.GetBlockCount() {
					require.Less(t, decoded, at)
					batch, _, err := BlockToSingularBatch(&rollupCfg, blocks[decoded])
					require.NoError(t, err)
					require.Equal(t, batch.Timestamp, span.GetBlockTimestamp(j))
					require.Equal(t, batch.Transactions, span.GetBlockTransactions(j))
					decoded++
				}
			}
			require.Equal(t, at, decoded)
			channels = append(channels, ch)
			co.DiscardCompressor()
			require.Nil(t, co.compressor)
			require.NoError(t, co.Reset())
			require.Zero(t, co.CompressionStats())
		}
		return channels
	}
	// Derive an exact-fill target from a real two-block output.
	ref, err := NewSpanChannelOut(1<<20, Brotli10, spec)
	require.NoError(t, err)
	for _, b := range blocks[:2] {
		_, err = ref.AddBlock(&rollupCfg, b)
		require.NoError(t, err)
	}
	require.NoError(t, ref.Close())
	exact := uint64(ref.ReadyBytes())
	for _, target := range []uint64{1, exact, exact + 1, 950, 15000} {
		serial := publish(1, target)
		require.Equal(t, serial, publish(2, target))
		require.Equal(t, serial, publish(4, target))
		require.Equal(t, serial, publish(MaxSpanCompressionWorkers, target))
	}
}

// All four private encoders must start before any can finish. Complete them in
// reverse order and put a smaller result after an overflowing prefix.
func TestParallelSpanOrder(t *testing.T) {
	blocks := prefixBlocks(t, 4)
	for _, cancelled := range []bool{false, true} {
		ctx, cancel := context.WithCancel(t.Context())
		co, err := NewSpanChannelOut(100, Brotli10, rollup.NewChainSpec(&rollupCfg))
		require.NoError(t, err)
		type job struct {
			size   int
			result chan []byte
		}
		started := make(chan job, 4)
		finished := make(chan int, 4)
		done := make(chan error, 1)
		co.compressPrefix = func(_ CompressionAlgo, input []byte) ([]byte, error) {
			j := job{len(input), make(chan []byte)}
			started <- j
			select {
			case data := <-j.result:
				finished <- j.size
				return data, nil
			case <-ctx.Done():
				finished <- j.size
				return nil, ctx.Err()
			}
		}
		go func() {
			_, err := co.AddBlocks(ctx, &rollupCfg, blocks)
			done <- err
		}()
		var jobs []job
		for range blocks {
			select {
			case j := <-started:
				jobs = append(jobs, j)
			case <-time.After(10 * time.Second):
				cancel()
				t.Fatal("workers did not overlap")
			}
		}
		slices.SortFunc(jobs, func(a, b job) int { return a.size - b.size })
		if cancelled {
			cancel()
			require.ErrorIs(t, <-done, context.Canceled)
			require.Len(t, finished, 4)
			continue
		}
		for i := 3; i >= 0; i-- {
			jobs[i].result <- bytes.Repeat([]byte{byte(i)}, []int{50, 101, 40, 65}[i])
			require.Equal(t, jobs[i].size, <-finished)
		}
		require.ErrorIs(t, <-done, ErrCompressorFull)
		cancel()
		require.Equal(t, jobs[0].size, co.InputBytes())
		require.Equal(t, 50, co.ReadyBytes())
		require.EqualValues(t, 2, co.CompressionStats().Wasted)
	}
}

func TestParallelSpanLimits(t *testing.T) {
	blocks := prefixBlocks(t, MaxSpanCompressionWorkers+1)
	co, err := NewSpanChannelOut(1000, Brotli10, rollup.NewChainSpec(&rollupCfg))
	require.NoError(t, err)
	_, err = co.AddBlocks(t.Context(), &rollupCfg, blocks)
	require.Error(t, err)
	require.Zero(t, co.InputBytes())
	limit := int(co.chainSpec.MaxRLPBytesPerChannel(blocks[0].Time()))
	co.rlp[0] = bytes.NewBuffer(make([]byte, limit))
	co.rlp[1] = bytes.NewBuffer(make([]byte, limit))
	co.sealedRLPBytes = limit
	require.NoError(t, co.compress())
	before := bytes.Clone(co.compressor.GetCompressed().Bytes())
	infos, err := co.AddBlocks(t.Context(), &rollupCfg, blocks[:4])
	require.ErrorIs(t, err, ErrTooManyRLPBytes)
	require.Empty(t, infos)
	require.Equal(t, limit, co.InputBytes())
	require.Equal(t, before, co.compressor.GetCompressed().Bytes())
}
