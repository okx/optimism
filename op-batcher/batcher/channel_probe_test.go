package batcher

import (
	"bytes"
	"context"
	"io"
	"math/big"
	"math/rand"
	"testing"

	"github.com/ethereum-optimism/optimism/op-batcher/metrics"
	"github.com/ethereum-optimism/optimism/op-node/rollup"
	"github.com/ethereum-optimism/optimism/op-node/rollup/derive"
	"github.com/ethereum-optimism/optimism/op-service/eth"
	"github.com/ethereum-optimism/optimism/op-service/testlog"
	"github.com/ethereum/go-ethereum/core/types"
	"github.com/ethereum/go-ethereum/log"
	"github.com/stretchr/testify/require"
)

// Drain the entire snapshot in tests that drive the block loop directly.
func (s *channelPublisher) processBlocks() error {
	return s.processPending(s.pendingBlocks(), eth.BlockID{}, pubInfo{forcePublish: true})
}

// Leave two blocks pending behind a real, highly compressible checkpoint.
func pendingProbe(t *testing.T, overshoot bool) *channelPublisher {
	cfg := channelManagerTestConfig(4096, derive.SpanBatchType)
	cfg.MaxChannelDuration = 10
	cfg.SeqWindowSize = 100
	cfg.InitRatioCompressor(1, derive.Brotli10)
	m := NewChannelManager(testlog.Logger(t, log.LevelCrit), new(metrics.TestMetrics), cfg, defaultTestRollupConfig)
	p := testPublisher(t, m)
	for i := int64(1); i <= 3; i++ {
		block := newMiniL2BlockWithNumberParent(0, big.NewInt(i), m.tip)
		data := bytes.Repeat([]byte("span probe data"), 500)
		if i == 3 && overshoot {
			rand.New(rand.NewSource(92)).Read(data)
		}
		tx := types.NewTx(&types.LegacyTx{Nonce: uint64(i), Gas: 500000, Data: data, V: big.NewInt(27)})
		block = block.WithBody(types.Body{Transactions: append(block.Transactions(), tx)})
		require.NoError(t, m.AddL2Block(block))
	}
	_, err := p.TxData(eth.BlockID{}, false, pubInfo{})
	require.ErrorIs(t, err, io.EOF)
	require.Equal(t, 1, p.blockCursor)
	require.Equal(t, 2, p.currentChannel.deferred)
	require.Zero(t, p.currentChannel.TotalFrames())
	return p
}

func TestPendingProbeClose(t *testing.T) {
	for _, mode := range []string{"force", "timeout", "paused", "overshoot"} {
		t.Run(mode, func(t *testing.T) {
			p := pendingProbe(t, mode == "overshoot")
			p.loadingPaused = mode == "paused"
			pi := pubInfo{forcePublish: mode == "force" || mode == "overshoot", ignoreMaxChannelDuration: mode == "paused"}
			tx, err := p.TxData(eth.BlockID{Number: 10}, false, pi)
			require.NoError(t, err)
			ch := p.currentChannel
			accepted := 3
			if mode == "overshoot" {
				accepted = 2
				require.ErrorIs(t, ch.FullErr(), derive.ErrCompressorFull)
			}
			if mode == "timeout" {
				require.ErrorIs(t, ch.FullErr(), ErrMaxDurationReached)
			}
			require.Equal(t, accepted, p.blockCursor)
			require.Equal(t, 3-accepted, p.pendingBlocks())
			require.Len(t, ch.blocks, accepted)
			require.Equal(t, uint64(accepted), ch.LatestL2().Number)
			span := ch.co.(*derive.SpanChannelOut)
			stats := span.CompressionStats()
			require.Equal(t, ch.InputBytes(), stats.AcceptedBytes)
			require.GreaterOrEqual(t, stats.Calls, uint64(2))
			p.TxFailed(tx.ID())
			retry, err := p.TxData(eth.BlockID{}, false, pubInfo{})
			require.NoError(t, err)
			require.Equal(t, tx, retry)
			require.Equal(t, stats, span.CompressionStats())
			if mode == "overshoot" {
				_, err = p.TxData(eth.BlockID{}, false, pubInfo{})
				require.NoError(t, err)
				require.Equal(t, 3, p.blockCursor)
				require.Len(t, p.currentChannel.blocks, 1)
				require.Equal(t, uint64(3), p.currentChannel.blocks[0].NumberU64())
			}
		})
	}
}

type interruptedProbe struct {
	*derive.SpanChannelOut
	interrupt func()
}

func (p *interruptedProbe) AddBlockGroup(ctx context.Context, cfg *rollup.Config, blocks []*types.Block) ([]*derive.L1BlockInfo, error) {
	infos, err := p.SpanChannelOut.AddBlockGroup(ctx, cfg, blocks)
	p.interrupt()
	return infos, err
}

func TestStaleSpanProbe(t *testing.T) {
	for _, mode := range []string{"prune", "prune-prefix", "clear", "cancel", "reorg", "invalidate"} {
		t.Run(mode, func(t *testing.T) {
			p := pendingProbe(t, false)
			ctx, cancel := context.WithCancel(t.Context())
			defer cancel()
			p.ctx = ctx
			ch := p.currentChannel
			ch.co = &interruptedProbe{ch.co.(*derive.SpanChannelOut), func() {
				p.mu.Lock()
				defer p.mu.Unlock()
				switch mode {
				case "prune-prefix":
					p.PruneSafeBlocks(1)
					p.PruneChannels(0)
				case "prune":
					p.PruneSafeBlocks(2)
					p.PruneChannels(0)
				case "clear":
					p.Clear(eth.BlockID{})
				case "cancel":
					cancel()
				case "reorg":
					require.ErrorIs(t, p.AddL2Block(p.blocks[0].Block), ErrReorg)
				case "invalidate":
					p.handleChannelInvalidated(ch)
				}
			}}
			_, err := p.TxData(eth.BlockID{}, false, pubInfo{forcePublish: true})
			want := io.EOF
			pending := 3
			switch mode {
			case "cancel":
				want = context.Canceled
			case "reorg":
				want = ErrReorg
			case "prune-prefix":
				pending = 2
			case "prune":
				pending = 1
			case "clear":
				pending = 0
			}
			require.ErrorIs(t, err, want)
			require.Zero(t, p.blockCursor)
			require.Equal(t, pending, p.pendingBlocks())
			require.Empty(t, p.channelQueue)
			require.Empty(t, p.txChannels)
			require.Zero(t, ch.TotalFrames())
		})
	}
}

func TestProbeFirstBlockOverRLP(t *testing.T) {
	cfg := channelManagerTestConfig(4096, derive.SpanBatchType)
	p := testPublisher(t, NewChannelManager(testlog.Logger(t, log.LevelCrit), metrics.NoopMetrics, cfg, defaultTestRollupConfig))
	block := newMiniL2BlockWithNumberParent(0, big.NewInt(1), p.tip)
	limit := rollup.NewChainSpec(defaultTestRollupConfig).MaxRLPBytesPerChannel(block.Time())
	tx := types.NewTx(&types.LegacyTx{Data: make([]byte, limit), V: big.NewInt(27)})
	require.NoError(t, p.AddL2Block(block.WithBody(types.Body{Transactions: append(block.Transactions(), tx)})))
	_, err := p.TxData(eth.BlockID{}, false, pubInfo{})
	require.ErrorIs(t, err, derive.ErrTooManyRLPBytes)
	require.Equal(t, 1, p.pendingBlocks())
	require.Empty(t, p.channelQueue)
	require.Empty(t, p.txChannels)
}
