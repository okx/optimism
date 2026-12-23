package batcher

import (
	"math/big"
	"runtime"
	"testing"
	"time"

	"github.com/ethereum-optimism/optimism/op-batcher/metrics"
	"github.com/ethereum-optimism/optimism/op-node/rollup/derive"
	"github.com/ethereum-optimism/optimism/op-service/eth"
	"github.com/ethereum-optimism/optimism/op-service/testlog"
	"github.com/ethereum/go-ethereum/core/types"
	"github.com/ethereum/go-ethereum/log"
	"github.com/ethereum/go-ethereum/trie"
	"github.com/stretchr/testify/require"
)

// These checks observe collectability, not backing-array slots. Keeping the manager alive is
// essential: otherwise even the old implementation passes after the entire queue becomes garbage.
func TestChannelManagerGC(t *testing.T) {
	for _, scenario := range []string{
		"prune_channels_partial", "prune_channels_all",
		"prune_blocks_partial", "prune_blocks_all", "clear",
		"invalidate_channels",
	} {
		t.Run(scenario, func(t *testing.T) {
			finalized := make(chan struct{}, 32)
			manager, want := prepareChannelManagerGC(t, scenario, finalized)
			deadline := time.Now().Add(10 * time.Second)
			got := 0
			for got < want && time.Now().Before(deadline) {
				runtime.GC()
				select {
				case <-finalized:
					got++
				case <-time.After(20 * time.Millisecond):
				}
			}
			// Validate retained data as well as keeping all legitimate queue roots alive through GC.
			for _, c := range manager.channelQueue {
				require.NotZero(t, c.co.(*gcTrackedChannelOut).data[0])
			}
			for _, b := range manager.blocks {
				require.NotNil(t, b.Block)
				require.NotEmpty(t, b.Transactions()[0].Data())
			}
			runtime.KeepAlive(manager)
			require.Equal(t, want, got,
				"removed payloads remain reachable while the retained manager is alive (GC callbacks)")
		})
	}
}

// The embedded interface supplies unused ChannelOut methods. A real manager/channel holds the
// large allocation through co, just as it holds a SpanChannelOut's buffers and transaction slices.
type gcTrackedChannelOut struct {
	derive.ChannelOut
	data [256 * 1024]byte
}

func (c *gcTrackedChannelOut) ID() derive.ChannelID {
	var id derive.ChannelID
	id[0] = c.data[0]
	return id
}

func newGCTrackedChannel(i int, finalized chan<- struct{}) *channel {
	out := &gcTrackedChannelOut{}
	out.data[0] = byte(i + 1)
	runtime.SetFinalizer(out, func(*gcTrackedChannelOut) { finalized <- struct{}{} })
	return &channel{ChannelBuilder: &ChannelBuilder{co: out}}
}

func newGCTrackedBlock(i int, finalized chan<- struct{}) SizedBlock {
	data := make([]byte, 256*1024)
	data[0] = byte(i + 1)
	tx := types.NewTx(&types.LegacyTx{Data: data})
	block := types.NewBlock(&types.Header{Number: big.NewInt(int64(i + 1))},
		&types.Body{Transactions: []*types.Transaction{tx}}, nil, trie.NewStackTrie(nil), types.DefaultBlockConfig)
	runtime.SetFinalizer(block, func(*types.Block) { finalized <- struct{}{} })
	return ToSizedBlock(block)
}

//go:noinline
func prepareChannelManagerGC(t *testing.T, scenario string, finalized chan<- struct{}) (*channelManager, int) {
	t.Helper()
	const count = 8
	const keep = 2
	manager := NewChannelManager(testlog.Logger(t, log.LevelError), metrics.NoopMetrics,
		channelManagerTestConfig(100, derive.SpanBatchType), defaultTestRollupConfig)
	switch scenario {
	case "prune_channels_partial", "prune_channels_all", "invalidate_channels":
		for i := 0; i < count; i++ {
			manager.channelQueue = append(manager.channelQueue, newGCTrackedChannel(i, finalized))
		}
		manager.currentChannel = manager.channelQueue[0]
		if scenario == "invalidate_channels" {
			manager.txChannels["invalidated"] = manager.channelQueue[keep]
			manager.handleChannelInvalidated(manager.channelQueue[keep])
			require.Len(t, manager.channelQueue, keep)
			require.Empty(t, manager.txChannels)
			require.Nil(t, manager.currentChannel)
			return manager, count - keep
		}
		n := count - keep
		if scenario == "prune_channels_all" {
			n = count
		}
		manager.PruneChannels(n)
		require.Len(t, manager.channelQueue, count-n)
		require.Nil(t, manager.currentChannel)
		return manager, n
	case "prune_blocks_partial", "prune_blocks_all":
		for i := 0; i < count; i++ {
			block := newGCTrackedBlock(i, finalized)
			manager.blocks.Enqueue(block)
			manager.retainedBytes += block.Size()
		}
		// Prune past the cursor to exercise pending-byte accounting before references are cleared.
		manager.blockCursor = 1
		n := count - keep
		if scenario == "prune_blocks_all" {
			n = count
		}
		manager.PruneSafeBlocks(n)
		require.Len(t, manager.blocks, count-n)
		require.Zero(t, manager.blockCursor)
		return manager, n
	case "clear":
		for i := 0; i < count; i++ {
			manager.blocks.Enqueue(newGCTrackedBlock(i, finalized))
			manager.channelQueue = append(manager.channelQueue, newGCTrackedChannel(i, finalized))
		}
		manager.currentChannel = manager.channelQueue[0]
		manager.txChannels["pending"] = manager.channelQueue[0]
		manager.Clear(eth.BlockID{Number: 123})
		require.Empty(t, manager.blocks)
		require.Empty(t, manager.channelQueue)
		require.Empty(t, manager.txChannels)
		require.Nil(t, manager.currentChannel)
		require.EqualValues(t, 123, manager.l1OriginLastSubmittedChannel.Number)
		return manager, 2 * count
	default:
		t.Fatalf("unknown GC scenario %s", scenario)
		return nil, 0
	}
}
