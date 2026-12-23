package batcher

import (
	"context"
	"errors"
	"io"
	"math/big"
	"sync"
	"testing"

	"github.com/ethereum-optimism/optimism/op-batcher/flags"
	"github.com/ethereum-optimism/optimism/op-batcher/metrics"
	"github.com/ethereum-optimism/optimism/op-node/rollup"
	"github.com/ethereum-optimism/optimism/op-node/rollup/derive"
	"github.com/ethereum-optimism/optimism/op-service/eth"
	"github.com/ethereum-optimism/optimism/op-service/testlog"
	"github.com/ethereum/go-ethereum/common"
	"github.com/ethereum/go-ethereum/core/types"
	"github.com/ethereum/go-ethereum/log"
	"github.com/stretchr/testify/require"
	"github.com/urfave/cli/v2"
)

func TestSpanCompressionWorkersFlag(t *testing.T) {
	run := func(args ...string) (int, error) {
		n := -1
		app := &cli.App{Flags: flags.Flags, Action: func(ctx *cli.Context) error {
			n = NewConfig(ctx).SpanCompressionWorkers
			return nil
		}}
		err := app.Run(append([]string{"op-batcher"}, args...))
		return n, err
	}
	n, err := run()
	require.NoError(t, err)
	require.Equal(t, 1, n)
	t.Setenv("OP_BATCHER_SPAN_COMPRESSION_WORKERS", "2")
	n, err = run()
	require.NoError(t, err)
	require.Equal(t, 2, n)
	n, err = run("--span-compression-workers=4")
	require.NoError(t, err)
	require.Equal(t, 4, n)
	n, err = run("--span-compression-workers=8")
	require.NoError(t, err)
	require.Equal(t, 8, n)
	for _, v := range []string{"-1", "0", "9"} {
		_, err = run("--span-compression-workers=" + v)
		require.Error(t, err)
	}
}

func TestParallelPublication(t *testing.T) {
	for _, mode := range []string{"retry", "invalidate", "clear", "prune", "prefix", "reorg", "cancel", "switch-da"} {
		t.Run(mode, func(t *testing.T) {
			logger := testlog.Logger(t, log.LevelCrit)
			cfg := channelManagerTestConfig(64, derive.SpanBatchType)
			cfg.ChannelTimeout = 10
			cfg.SpanCompressionWorkers = 4
			cfg.InitRatioCompressor(1, derive.Brotli10)
			cfg.CompressorConfig.TargetOutputSize = 1
			m := NewChannelManager(logger, metrics.NoopMetrics, cfg, defaultTestRollupConfig)
			l := &BatchSubmitter{DriverSetup: DriverSetup{Log: logger}, channelMgr: m}
			ctx, cancel := context.WithCancel(t.Context())
			defer cancel()
			head := eth.BlockID{Number: 1}
			first := newMiniL2BlockWithNumberParent(4, big.NewInt(1), common.Hash{})
			require.NoError(t, m.AddL2Block(first))
			tx, err := l.nextTxData(ctx, head, false, pubInfo{})
			require.NoError(t, err)
			old := m.currentChannel
			retry, err := m.nextTxData(old)
			require.NoError(t, err)
			for old.HasTxData() {
				_, err = m.nextTxData(old)
				require.NoError(t, err)
			}
			entered, release := make(chan struct{}, 4), make(chan struct{})
			unblock := sync.OnceFunc(func() { close(release) })
			defer unblock()
			m.SetChannelOutFactory(func(c ChannelConfig, r *rollup.Config) (derive.ChannelOut, error) {
				co, err := NewChannelOut(c, r)
				if err != nil {
					return nil, err
				}
				if !c.UseBlobs {
					derive.TestWithSpanCompressionBarrier(func() {
						entered <- struct{}{}
						<-release
					})(co.(*derive.SpanChannelOut))
				}
				return co, nil
			})
			for i := 2; i <= 6; i++ {
				require.NoError(t, m.AddL2Block(newMiniL2BlockWithNumberParent(3, big.NewInt(int64(i)), m.tip)))
			}
			done := make(chan error, 1)
			var got txData
			go func() {
				var err error
				got, err = l.nextTxData(ctx, head, false, pubInfo{})
				done <- err
			}()
			for range cfg.SpanCompressionWorkers {
				awaitPublication(t, entered)
			}
			building := m.currentChannel
			progressed := make(chan struct{})
			go func() {
				defer close(progressed)
				l.recordConfirmedTx(tx.ID(), &types.Receipt{BlockNumber: big.NewInt(2)})
				switch mode {
				case "invalidate":
					l.recordConfirmedTx(retry.ID(), &types.Receipt{BlockNumber: big.NewInt(12)})
				case "retry":
					l.recordFailedTx(retry.ID(), errors.New("retry"))
				}
				l.unsafeDABytes()
			}()
			awaitPublication(t, progressed)
			require.Contains(t, old.confirmedTransactions, tx.ID().String())
			l.channelMgrMutex.Lock()
			switch mode {
			case "clear":
				m.Clear(eth.BlockID{})
			case "prune":
				m.PruneSafeBlocks(2)
				m.PruneChannels(1)
			case "prefix":
				m.PruneSafeBlocks(1)
				m.PruneChannels(1)
			case "reorg":
				require.ErrorIs(t, m.AddL2Block(first), ErrReorg)
			case "cancel":
				cancel()
			case "switch-da":
				cfg.UseBlobs = true
				m.cfgProvider = cfg
			}
			l.channelMgrMutex.Unlock()
			unblock()
			err = awaitPublication(t, done)
			switch mode {
			case "retry":
				require.NoError(t, err)
				require.Equal(t, retry, got)
				require.True(t, building.HasTxData())
				require.Equal(t, 4, m.pendingBlocks())
			case "prefix", "switch-da":
				require.NoError(t, err)
				require.Equal(t, 4, m.pendingBlocks())
				require.EqualValues(t, 2, m.currentChannel.LatestL2().Number)
				require.Equal(t, mode == "switch-da", got.asBlob)
				require.Equal(t, mode == "prefix", building == m.currentChannel)
			default:
				expected := io.EOF
				if mode == "reorg" {
					expected = ErrReorg
				}
				if mode == "cancel" {
					expected = context.Canceled
				}
				require.ErrorIs(t, err, expected)
				require.Nil(t, m.currentChannel)
				require.Equal(t, emptyTxData, got)
				require.Equal(t, map[string]int{"clear": 0, "invalidate": 6, "prune": 4, "cancel": 5, "reorg": 5}[mode], m.pendingBlocks())
			}
		})
	}
}

func TestParallelPublicationPartialPrune(t *testing.T) {
	cfg := channelManagerTestConfig(4096, derive.SpanBatchType)
	cfg.SpanCompressionWorkers = 2
	cfg.InitRatioCompressor(1, derive.Brotli10)
	logger := testlog.Logger(t, log.LevelCrit)
	m := NewChannelManager(logger, metrics.NoopMetrics, cfg, defaultTestRollupConfig)
	l := &BatchSubmitter{DriverSetup: DriverSetup{Log: logger}, channelMgr: m}
	for i := 1; i <= 2; i++ {
		require.NoError(t, m.AddL2Block(newMiniL2BlockWithNumberParent(1, big.NewInt(int64(i)), m.tip)))
	}
	_, err := l.nextTxData(t.Context(), eth.BlockID{}, false, pubInfo{})
	require.ErrorIs(t, err, io.EOF)
	require.Equal(t, 2, m.blockCursor)
	for i := 3; i <= 4; i++ {
		require.NoError(t, m.AddL2Block(newMiniL2BlockWithNumberParent(30, big.NewInt(int64(i)), m.tip)))
	}
	entered, release := make(chan struct{}, 2), make(chan struct{})
	unblock := sync.OnceFunc(func() { close(release) })
	defer unblock()
	derive.TestWithSpanCompressionBarrier(func() { entered <- struct{}{}; <-release })(m.currentChannel.co.(*derive.SpanChannelOut))
	done := make(chan error, 1)
	go func() {
		_, err := l.nextTxData(t.Context(), eth.BlockID{}, false, pubInfo{})
		done <- err
	}()
	awaitPublication(t, entered)
	l.channelMgrMutex.Lock()
	m.PruneSafeBlocks(1)
	m.PruneChannels(0)
	l.channelMgrMutex.Unlock()
	unblock()
	require.ErrorIs(t, awaitPublication(t, done), io.EOF)
	require.Nil(t, m.currentChannel)
	require.Equal(t, 3, m.pendingBlocks())
	require.EqualValues(t, 2, m.blocks[0].NumberU64())
}
