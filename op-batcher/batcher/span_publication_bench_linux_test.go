package batcher

import (
	"encoding/binary"
	"fmt"
	"io"
	"math/big"
	"math/rand"
	"runtime"
	"syscall"
	"testing"
	"time"

	"github.com/ethereum-optimism/optimism/op-batcher/metrics"
	"github.com/ethereum-optimism/optimism/op-node/rollup/derive"
	"github.com/ethereum-optimism/optimism/op-service/eth"
	"github.com/ethereum/go-ethereum/common"
	"github.com/ethereum/go-ethereum/core/types"
	"github.com/ethereum/go-ethereum/log"
	"github.com/ethereum/go-ethereum/trie"
	"github.com/stretchr/testify/require"
)

// Measure one backlogged publisher, with no RPC or L1 receipt simulation.
// Linux getrusage counts both user and system time across all worker threads.
func BenchmarkSpanPublication(b *testing.B) {
	for _, tc := range []struct {
		kind           string
		blocks, frames int
	}{
		{"Rotating", 204, 6},
		{"Representative", 101, 6},
		{"ERC20", 48, 1},
		{"Diverse", 8, 6},
		{"Short", 32, 2},
	} {
		b.Run(tc.kind, func(b *testing.B) {
			blocks := publicationBlocks(tc.kind, tc.blocks)
			for _, workers := range []int{1, 2, 4, 8} {
				b.Run(fmt.Sprintf("workers=%d", workers), func(b *testing.B) {
					benchmarkPublisher(b, blocks, tc.frames, workers)
				})
			}
		})
	}
}

// Synthetic deposit plus 100 legacy transactions per one-second block.
// Signature fields are deterministic random bytes. No EVM execution is involved.
func publicationBlocks(kind string, count int) []*types.Block {
	rng := rand.New(rand.NewSource(1376))
	var rotation [16][5476]byte
	for i := range rotation {
		rng.Read(rotation[i][:])
	}
	blocks := make([]*types.Block, count)
	var parent common.Hash
	for i := range blocks {
		base := newMiniL2BlockWithNumberParent(0, big.NewInt(int64(i+1)), parent)
		txs := base.Transactions()
		for j := range 100 {
			n := i*100 + j
			to := common.Address{1}
			data := rotation[n%16][:]
			switch kind {
			case "Diverse":
				data = make([]byte, 5476)
				rng.Read(data)
			case "ERC20":
				data = make([]byte, 68)
				copy(data, common.FromHex("0xa9059cbb"))
				rng.Read(data[16:36])
				binary.BigEndian.PutUint64(data[60:], uint64(n+1))
			}
			var sig [64]byte
			rng.Read(sig[:])
			txs = append(txs, types.NewTx(&types.LegacyTx{
				To: &to, Nonce: uint64(n), Gas: 200000, GasPrice: big.NewInt(1), Data: data,
				V: big.NewInt(27), R: new(big.Int).SetBytes(sig[:32]), S: new(big.Int).SetBytes(sig[32:]),
			}))
		}
		h := base.Header()
		h.Time = uint64(i + 1)
		blocks[i] = types.NewBlock(h, &types.Body{Transactions: txs}, nil, trie.NewStackTrie(nil), types.DefaultBlockConfig)
		parent = blocks[i].Hash()
	}
	return blocks
}

func processSeconds(b *testing.B) float64 {
	var r syscall.Rusage
	require.NoError(b, syscall.Getrusage(syscall.RUSAGE_SELF, &r))
	return float64(r.Utime.Nano()+r.Stime.Nano()) / 1e9
}

func sampleHeap() func() uint64 {
	stop, peak := make(chan struct{}), make(chan uint64, 1)
	go func() {
		tick := time.NewTicker(25 * time.Millisecond)
		defer tick.Stop()
		var high uint64
		for {
			select {
			case <-tick.C:
				var mem runtime.MemStats
				runtime.ReadMemStats(&mem)
				high = max(high, mem.HeapAlloc)
			case <-stop:
				peak <- high
				return
			}
		}
	}()
	return func() uint64 {
		close(stop)
		return <-peak
	}
}

func benchmarkPublisher(b *testing.B, blocks []*types.Block, frames, workers int) {
	cfg := channelManagerTestConfig(eth.MaxBlobDataSize-1, derive.SpanBatchType)
	cfg.SpanCompressionWorkers = workers
	cfg.UseBlobs = true
	cfg.TargetNumFrames = frames
	cfg.InitRatioCompressor(1, derive.Brotli10)
	rc := *defaultTestRollupConfig
	rc.FjordTime = new(uint64)
	rc.BlockTime = 1
	b.ReportAllocs()
	b.ResetTimer()
	b.StopTimer()
	for range b.N {
		m := NewChannelManager(log.NewLogger(log.DiscardHandler()), metrics.NoopMetrics, cfg, &rc)
		for _, block := range blocks {
			require.NoError(b, m.AddL2Block(block))
		}
		l := BatchSubmitter{channelMgr: m}
		runtime.GC()
		peak := sampleHeap()
		durations := make([]time.Duration, 0, len(blocks))
		start := processSeconds(b)
		now := time.Now()
		last := now
		b.StartTimer()
		for m.pendingBlocks() > 0 || m.firstWithTxData() != nil {
			_, err := l.nextTxData(b.Context(), eth.BlockID{}, false, pubInfo{ignoreMaxChannelDuration: true})
			if err == io.EOF && m.pendingBlocks() == 0 {
				_, err = l.nextTxData(b.Context(), eth.BlockID{}, false, pubInfo{forcePublish: true})
			}
			require.NoError(b, err)
			if len(m.channelQueue) > len(durations) {
				end := time.Now()
				durations = append(durations, end.Sub(last))
				last = end
			}
		}
		b.StopTimer()
		wall := time.Since(now).Seconds()
		used := processSeconds(b) - start
		high := peak()
		runtime.GC()
		var mem runtime.MemStats
		runtime.ReadMemStats(&mem)
		var input, output, blobs int
		var calls, bytes, waste, wasteBytes uint64
		for i, ch := range m.channelQueue {
			s := ch.co.(*derive.SpanChannelOut).CompressionStats()
			calls += s.Calls
			bytes += s.InputBytes
			waste += s.Wasted
			wasteBytes += s.WastedBytes
			input += ch.InputBytes()
			output += ch.OutputBytes()
			blobs += ch.TotalFrames()
			b.Logf("end=%d input=%d framed=%d blobs=%d wall=%s", ch.LatestL2().Number, ch.InputBytes(), ch.OutputBytes(), ch.TotalFrames(), durations[i])
		}
		runtime.KeepAlive(m)
		b.ReportMetric(used, "cpu-s/op")
		b.ReportMetric(float64(len(blocks)*100)/wall, "tx/s")
		b.ReportMetric(float64(high), "peak-heap-B")
		b.ReportMetric(float64(mem.HeapAlloc), "live-heap-B")
		b.ReportMetric(float64(input), "rlp-B/op")
		b.ReportMetric(float64(output), "framed-B/op")
		b.ReportMetric(float64(blobs), "blobs/op")
		b.ReportMetric(float64(calls), "calls/op")
		b.ReportMetric(float64(bytes), "compressed-input-B/op")
		b.ReportMetric(float64(waste), "wasted/op")
		b.ReportMetric(float64(wasteBytes), "wasted-B/op")
	}
}
