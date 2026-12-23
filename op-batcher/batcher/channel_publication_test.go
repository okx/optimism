package batcher

import (
	"context"
	"errors"
	"io"
	"math/big"
	"sync"
	"testing"
	"time"

	"github.com/ethereum-optimism/optimism/op-batcher/metrics"
	"github.com/ethereum-optimism/optimism/op-node/rollup"
	"github.com/ethereum-optimism/optimism/op-node/rollup/derive"
	"github.com/ethereum-optimism/optimism/op-service/eth"
	"github.com/ethereum-optimism/optimism/op-service/testlog"
	"github.com/ethereum/go-ethereum/common"
	"github.com/ethereum/go-ethereum/core/types"
	"github.com/ethereum/go-ethereum/log"
	"github.com/stretchr/testify/require"
)

// Block at the ChannelOut boundary so the test controls exactly when the
// real compressor can finish. Timeouts only guard against deadlocks.
type blockedChannelOut struct {
	derive.ChannelOut
	onClose bool
	wait    func()
}

func (o *blockedChannelOut) AddBlock(cfg *rollup.Config, b *types.Block) (*derive.L1BlockInfo, error) {
	if !o.onClose {
		o.wait()
	}
	return o.ChannelOut.AddBlock(cfg, b)
}

func (o *blockedChannelOut) Close() error {
	if o.onClose {
		o.wait()
	}
	return o.ChannelOut.Close()
}

func awaitPublication[T any](t *testing.T, ch <-chan T) T {
	t.Helper()
	select {
	case result := <-ch:
		return result
	case <-time.After(10 * time.Second):
		t.Fatal("publication or receipt processing stalled")
	}
	var zero T
	return zero
}

func TestPublicationDuringCompression(t *testing.T) {
	for _, mode := range []string{"add", "timeout-close", "force", "invalidate", "clear", "prune", "prefix", "cancel", "reorg"} {
		t.Run(mode, func(t *testing.T) {
			logger := testlog.Logger(t, log.LevelCrit)
			cfg := channelManagerTestConfig(64, derive.SpanBatchType)
			cfg.ChannelTimeout = 10
			cfg.MaxChannelDuration = 20
			cfg.InitRatioCompressor(1, derive.Brotli10)
			cfg.CompressorConfig.TargetOutputSize = 1
			m := NewChannelManager(logger, new(metrics.TestMetrics), cfg, defaultTestRollupConfig)
			l := &BatchSubmitter{DriverSetup: DriverSetup{Log: logger}, channelMgr: m}
			ctx, cancel := context.WithCancel(t.Context())
			defer cancel()
			head := eth.BlockID{Number: 1}

			// Keep two or more real transactions outstanding on an older channel.
			first := newMiniL2BlockWithNumberParent(4, big.NewInt(1), common.Hash{})
			require.NoError(t, m.AddL2Block(first))
			tx, err := l.nextTxData(ctx, head, false, pubInfo{})
			require.NoError(t, err)
			old := m.currentChannel
			outstanding := []txData{tx}
			for old.HasTxData() {
				tx, err = m.nextTxData(old)
				require.NoError(t, err)
				outstanding = append(outstanding, tx)
			}
			require.GreaterOrEqual(t, len(outstanding), 2)

			entered, release := make(chan struct{}), make(chan struct{})
			unblock := sync.OnceFunc(func() { close(release) })
			defer unblock()
			wait := sync.OnceFunc(func() { close(entered); <-release })
			onClose := mode == "force" || mode == "timeout-close" || mode == "clear" || mode == "cancel"
			if onClose {
				m.defaultCfg.CompressorConfig.TargetOutputSize = 120000
			}
			m.SetChannelOutFactory(func(cfg ChannelConfig, rollupCfg *rollup.Config) (derive.ChannelOut, error) {
				co, err := NewChannelOut(cfg, rollupCfg)
				return &blockedChannelOut{co, onClose, wait}, err
			})
			second := newMiniL2BlockWithNumberParent(2, big.NewInt(2), first.Hash())
			third := newMiniL2BlockWithNumberParent(2, big.NewInt(3), second.Hash())
			require.NoError(t, m.AddL2Block(second))
			pi := pubInfo{}
			if onClose {
				_, err = l.nextTxData(ctx, head, false, pi)
				require.ErrorIs(t, err, io.EOF)
				if mode == "timeout-close" {
					head.Number = 200
				} else {
					pi.forcePublish = true
				}
			}
			type result struct {
				data txData
				err  error
			}
			done := make(chan result, 1)
			go func() {
				data, err := l.nextTxData(ctx, head, false, pi)
				done <- result{data, err}
			}()
			awaitPublication(t, entered)

			progressed := make(chan struct{})
			go func() {
				defer close(progressed)
				l.recordConfirmedTx(outstanding[0].ID(), &types.Receipt{BlockNumber: big.NewInt(2)})
				if mode == "invalidate" {
					l.recordConfirmedTx(outstanding[1].ID(), &types.Receipt{BlockNumber: big.NewInt(12)})
				} else if mode == "force" {
					l.recordFailedDARequest(outstanding[1].ID(), errors.New("DA failed"))
				} else {
					l.recordFailedTx(outstanding[1].ID(), errors.New("send failed"))
				}
				l.unsafeDABytes()
			}()
			awaitPublication(t, progressed)
			require.Contains(t, old.confirmedTransactions, outstanding[0].ID().String())
			require.NotContains(t, m.txChannels, outstanding[1].ID().String())

			if mode == "prefix" || mode == "prune" {
				safe := first
				if mode == "prune" {
					safe = second
				}
				l.syncAndPrune(&eth.SyncStatus{
					CurrentL1: eth.L1BlockRef{Number: 3}, HeadL1: eth.L1BlockRef{Number: 4},
					LocalSafeL2: eth.L2BlockRef{Number: safe.NumberU64(), Hash: safe.Hash()},
					UnsafeL2:    eth.L2BlockRef{Number: 3, Hash: third.Hash()},
				})
			}
			l.channelMgrMutex.Lock()
			switch mode {
			case "clear":
				m.Clear(eth.BlockID{Number: 45})
				require.NoError(t, m.AddL2Block(first))
			case "cancel":
				cancel()
			case "reorg":
				require.ErrorIs(t, m.AddL2Block(first), ErrReorg)
			default:
				require.NoError(t, m.AddL2Block(third))
			}
			l.channelMgrMutex.Unlock()
			unblock()
			got := awaitPublication(t, done)
			switch mode {
			case "prefix":
				require.NoError(t, got.err)
				require.Len(t, m.channelQueue, 1)
				require.Equal(t, 1, m.blockCursor)
				require.Equal(t, 1, m.pendingBlocks())
				require.Equal(t, second.Hash(), m.currentChannel.LatestL2().Hash)
				require.Equal(t, m.currentChannel.ID(), got.data.ID()[0].chID)
			case "add", "force", "timeout-close":
				require.NoError(t, got.err)
				// A retry must precede frames generated while the failure arrived.
				require.Equal(t, outstanding[1], got.data)
				require.Equal(t, 2, m.blockCursor)
				require.Equal(t, 1, m.pendingBlocks())
				require.True(t, m.currentChannel.HasTxData())
				require.Equal(t, second.Hash(), m.currentChannel.LatestL2().Hash)
			case "invalidate", "clear", "prune":
				require.ErrorIs(t, got.err, io.EOF)
				require.Empty(t, m.channelQueue)
				require.Empty(t, m.txChannels)
				require.Zero(t, m.blockCursor)
				if mode == "invalidate" {
					require.Equal(t, 3, m.pendingBlocks())
				} else {
					require.Equal(t, 1, m.pendingBlocks())
				}
			case "cancel":
				require.ErrorIs(t, got.err, context.Canceled)
				require.Equal(t, 1, m.pendingBlocks())
				require.Len(t, m.channelQueue, 1)
			case "reorg":
				require.ErrorIs(t, got.err, ErrReorg)
				_, err = l.nextTxData(ctx, head, false, pi)
				require.ErrorIs(t, err, ErrReorg)
				m.Clear(eth.BlockID{})
				_, err = l.nextTxData(ctx, head, false, pi)
				require.ErrorIs(t, err, io.EOF)
			}
		})
	}
}

// Singular channels can already have pending transactions while the same
// builder is adding blocks. Its snapshot must not undo receipt updates.
func TestPublicationMergesLiveReceipts(t *testing.T) {
	cfg := channelManagerTestConfig(80, derive.SingularBatchType)
	cfg.InitNoneCompressor()
	cfg.ChannelTimeout = 10
	cfg.CompressorConfig.TargetOutputSize = 120000
	logger := testlog.Logger(t, log.LevelCrit)
	m := NewChannelManager(logger, metrics.NoopMetrics, cfg, defaultTestRollupConfig)
	l := &BatchSubmitter{DriverSetup: DriverSetup{Log: logger}, channelMgr: m}
	chain := newChain(3)
	for _, b := range chain[:2] {
		require.NoError(t, m.AddL2Block(b))
	}
	tx, err := l.nextTxData(t.Context(), eth.BlockID{}, false, pubInfo{})
	require.NoError(t, err)
	ch := m.currentChannel
	require.False(t, ch.IsFull())
	retry, err := m.nextTxData(ch)
	require.NoError(t, err)
	for ch.HasTxData() {
		_, err = m.nextTxData(ch)
		require.NoError(t, err)
	}
	require.NoError(t, m.AddL2Block(chain[2]))
	entered, release := make(chan struct{}), make(chan struct{})
	unblock := sync.OnceFunc(func() { close(release) })
	defer unblock()
	ch.co = &blockedChannelOut{ChannelOut: ch.co, wait: func() { close(entered); <-release }}
	done := make(chan txData, 1)
	go func() {
		data, err := l.nextTxData(t.Context(), eth.BlockID{}, false, pubInfo{})
		if err != nil {
			t.Error(err)
		}
		done <- data
	}()
	awaitPublication(t, entered)
	progressed := make(chan struct{})
	go func() {
		defer close(progressed)
		l.recordConfirmedTx(tx.ID(), &types.Receipt{BlockNumber: big.NewInt(1)})
		l.recordFailedTx(retry.ID(), errors.New("retry"))
	}()
	awaitPublication(t, progressed)
	unblock()
	require.Equal(t, retry, awaitPublication(t, done))
	require.Equal(t, uint64(11), ch.timeout)
	require.ErrorIs(t, ch.timeoutReason, ErrChannelTimeoutClose)
	require.Len(t, ch.blocks, 3)
}
