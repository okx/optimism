package batcher

import (
	"context"
	"io"
	"math/big"
	"sync"
	"testing"
	"time"

	"github.com/ethereum-optimism/optimism/op-batcher/flags"
	"github.com/ethereum-optimism/optimism/op-node/rollup"
	"github.com/ethereum-optimism/optimism/op-node/rollup/derive"
	"github.com/ethereum-optimism/optimism/op-service/eth"
	"github.com/ethereum/go-ethereum/common"
	"github.com/ethereum/go-ethereum/core/types"
	"github.com/stretchr/testify/require"
	"github.com/urfave/cli/v2"
)

func TestLoadingLimitFlags(t *testing.T) {
	t.Setenv("OP_BATCHER_MAX_RETAINED_BYTES", "123456")
	app := &cli.App{Flags: flags.Flags, Action: func(ctx *cli.Context) error {
		cfg := NewConfig(ctx)
		require.EqualValues(t, 77, cfg.MaxRetainedBlocks)
		require.EqualValues(t, 123456, cfg.MaxRetainedBytes)
		return nil
	}}
	require.NoError(t, app.Run([]string{"op-batcher", "--max-retained-blocks=77"}))
}

// Hold the first compression across many sync polls with a fixed safe head.
// The loader must stop issuing block RPCs, keep signaling publication and
// resume at the exact next block once pruning reaches the low watermark.
func TestLoadingLimitsDuringCompression(t *testing.T) {
	for _, mode := range []string{"blocks", "bytes"} {
		t.Run(mode, func(t *testing.T) {
			bs, ep := setup(t, nil)
			bs.Config.NetworkTimeout = time.Minute
			m := bs.channelMgr
			cfg := channelManagerTestConfig(120000, derive.SpanBatchType)
			cfg.ChannelTimeout = 40
			cfg.InitRatioCompressor(1, derive.Brotli10)
			m.defaultCfg = cfg
			m.cfgProvider = cfg
			chain := make([]*types.Block, 21)
			parent := common.Hash{}
			for i := range chain {
				chain[i] = newMiniL2BlockWithNumberParent(2, big.NewInt(int64(i)), parent)
				parent = chain[i].Hash()
			}
			const limit = 8
			if mode == "blocks" {
				bs.Config.MaxRetainedBlocks = limit
			} else {
				bs.Config.MaxRetainedBytes = limit * chain[1].Size()
			}
			require.NoError(t, m.AddL2Block(chain[1]))
			entered, release := make(chan struct{}), make(chan struct{})
			unblock := sync.OnceFunc(func() { close(release) })
			defer unblock()
			wait := sync.OnceFunc(func() { close(entered); <-release })
			m.SetChannelOutFactory(func(cfg ChannelConfig, r *rollup.Config) (derive.ChannelOut, error) {
				co, err := NewChannelOut(cfg, r)
				return &blockedChannelOut{ChannelOut: co, wait: wait}, err
			})
			head := eth.BlockID{Number: 1}
			done := make(chan error, 1)
			go func() {
				_, err := bs.nextTxData(t.Context(), head, false, pubInfo{})
				done <- err
			}()
			awaitPublication(t, entered)

			for _, block := range chain[2:11] {
				ep.ethClient.ExpectBlockByNumber(block.Number(), block, nil)
			}
			ticks := make(chan time.Time)
			signals := make(chan pubInfo, 1)
			ctx, cancel := context.WithCancel(t.Context())
			var wg sync.WaitGroup
			wg.Add(1)
			go bs.blockLoadingLoopWithTicks(ctx, &wg, make(chan int64, 1), signals, ticks)
			defer func() { cancel(); wg.Wait() }()
			poll := func(safe int) {
				t.Helper()
				l1 := eth.L1BlockRef{Number: 1}
				ep.rollupClient.ExpectSyncStatus(&eth.SyncStatus{
					HeadL1: l1, CurrentL1: l1,
					LocalSafeL2: eth.L2BlockRef{Hash: chain[safe].Hash(), Number: uint64(safe)},
					UnsafeL2:    eth.L2BlockRef{Hash: chain[20].Hash(), Number: 20},
				}, nil)
				select {
				case ticks <- time.Now():
				case <-time.After(10 * time.Second):
					t.Fatal("loader stopped polling")
				}
				require.False(t, awaitPublication(t, signals).ignoreMaxChannelDuration)
			}
			for range 20 {
				poll(0)
				require.Equal(t, limit, m.pendingBlocks())
				require.Equal(t, uint64(limit)*chain[1].Size(), m.retainedBytes)
				require.True(t, m.loadingPaused)
			}
			ep.ethClient.AssertNumberOfCalls(t, "BlockByNumber", limit-1)
			unblock()
			require.ErrorIs(t, awaitPublication(t, done), io.EOF)

			// Even a stale catch-up signal must allow this channel to finish
			// when duration checks are disabled and no older channel can drain.
			tx, err := bs.nextTxData(t.Context(), head, false, pubInfo{ignoreMaxChannelDuration: true})
			require.NoError(t, err)
			require.Zero(t, m.pendingBlocks())
			poll(0)
			require.Len(t, m.blocks, limit)
			m.TxConfirmed(tx.ID(), eth.BlockID{Number: 2})
			poll(1)
			require.True(t, m.loadingPaused)
			require.Len(t, m.blocks, 7)
			require.Len(t, m.currentChannel.blocks, 7)
			ep.ethClient.AssertNumberOfCalls(t, "BlockByNumber", limit-1)
			poll(2)
			require.Equal(t, eth.ToBlockID(chain[10]), m.LastStoredBlock())
			require.Equal(t, 2, m.pendingBlocks())
			require.Len(t, m.blocks, limit)
			require.Equal(t, uint64(limit)*chain[1].Size(), m.retainedBytes)
			ep.ethClient.AssertExpectations(t)
			ep.rollupClient.AssertExpectations(t)
		})
	}
}

func TestLoadingDefersOversizedBlock(t *testing.T) {
	bs, ep := setup(t, nil)
	m := bs.channelMgr
	first := newMiniL2Block(0)
	large := newMiniL2BlockWithNumberParent(20, big.NewInt(1), first.Hash())
	bs.Config.MaxRetainedBytes = 2 * first.Size()
	require.Greater(t, large.Size(), bs.Config.MaxRetainedBytes)
	require.NoError(t, m.AddL2Block(first))
	load := func() {
		require.NoError(t, bs.loadBlocksIntoState(t.Context(), 1, 1, make(chan pubInfo, 1), make(chan int64, 1)))
	}
	ep.ethClient.ExpectBlockByNumber(large.Number(), large, nil)
	load()
	require.True(t, m.loadingPaused)
	require.Equal(t, large.Size(), m.deferredBlockSize)
	require.Equal(t, first.Size(), m.retainedBytes)
	require.Equal(t, eth.ToBlockID(first), m.LastStoredBlock())
	load()
	ep.ethClient.AssertNumberOfCalls(t, "BlockByNumber", 1)
	m.PruneSafeBlocks(1)
	ep.ethClient.ExpectBlockByNumber(large.Number(), large, nil)
	load()
	require.Equal(t, eth.ToBlockID(large), m.LastStoredBlock())
	require.Equal(t, large.Size(), m.retainedBytes)
	require.True(t, m.loadingPaused)
	require.Zero(t, m.deferredBlockSize)
	m.Clear(eth.BlockID{})
	require.Zero(t, m.retainedBytes)
	require.False(t, m.loadingPaused)
	ep.ethClient.AssertExpectations(t)
}

func TestLoadingLimitsRequireBothToRecover(t *testing.T) {
	bs, ep := setup(t, nil)
	m := bs.channelMgr
	block := newMiniL2Block(0)
	require.NoError(t, m.AddL2Block(block))
	for i := int64(1); i <= 3; i++ {
		block = newMiniL2BlockWithNumberParent(4, big.NewInt(i), block.Hash())
		require.NoError(t, m.AddL2Block(block))
	}
	bs.Config.MaxRetainedBlocks = 4
	bs.Config.MaxRetainedBytes = m.retainedBytes
	m.updateLoadingPause(&bs.Config)
	require.True(t, m.loadingPaused)
	// Counts alone would permit loading after a single prune. Keep bytes
	// above their low watermark until the second prune.
	m.PruneSafeBlocks(1)
	m.updateLoadingPause(&bs.Config)
	require.True(t, m.loadingPaused)
	m.PruneSafeBlocks(1)
	m.updateLoadingPause(&bs.Config)
	require.False(t, m.loadingPaused)

	// A parent mismatch still takes precedence when the block won't fit.
	fork := newMiniL2BlockWithNumberParent(20, big.NewInt(4), common.Hash{1})
	require.Greater(t, m.retainedBytes+fork.Size(), bs.Config.MaxRetainedBytes)
	ep.ethClient.ExpectBlockByNumber(fork.Number(), fork, nil)
	err := bs.loadBlocksIntoState(t.Context(), 4, 4, make(chan pubInfo, 1), make(chan int64, 1))
	require.ErrorIs(t, err, ErrReorg)
	require.True(t, m.reorg)
	require.Zero(t, m.deferredBlockSize)
}
