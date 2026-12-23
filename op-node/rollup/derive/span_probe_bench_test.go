package derive

import (
	"bytes"
	"crypto/sha256"
	"encoding/binary"
	"errors"
	"io"
	"math/big"
	"math/rand"
	"runtime"
	"testing"

	"github.com/ethereum-optimism/optimism/op-node/rollup"
	"github.com/ethereum-optimism/optimism/op-service/eth"
	"github.com/ethereum/go-ethereum/common"
	"github.com/ethereum/go-ethereum/core/types"
	"github.com/stretchr/testify/require"
)

const probeFrameSize = eth.MaxBlobDataSize - 1
const probeTarget = 6 * (probeFrameSize - FrameV0OverHeadSize)

func probeConfig() *rollup.Config {
	cfg := rollupCfg
	cfg.BlockTime = 1
	zero := uint64(0)
	cfg.FjordTime = &zero
	return &cfg
}

// The 16 binary calldata vectors model reuse and entropy, not valid proofs.
// Keep envelope randomness independent from calldata generation.
func probeFixture(t testing.TB, kind string, blocks, txs int) []*SingularBatch {
	dataRNG := rand.New(rand.NewSource(1376))
	env := rand.New(rand.NewSource(92))
	var vectors [16][5476]byte
	for i := range vectors {
		dataRNG.Read(vectors[i][:])
		copy(vectors[i][:4], vectors[0][:4])
	}
	to := common.Address{1}
	out := make([]*SingularBatch, blocks)
	for i := range out {
		b := &SingularBatch{Timestamp: rollupCfg.Genesis.L2Time + uint64(i), EpochNum: 1}
		for j := 0; j < txs; j++ {
			n := i*txs + j
			data := vectors[n%len(vectors)][:]
			switch {
			case kind == "diverse" || kind == "abrupt" && i >= blocks/2 || kind == "mixed" && j%20 == 0:
				data = make([]byte, len(data))
				dataRNG.Read(data)
			case kind == "erc20" || kind == "mixed" && j%2 == 1:
				data = make([]byte, 68)
				copy(data, []byte{0xa9, 0x05, 0x9c, 0xbb})
				dataRNG.Read(data[16:36])
				binary.BigEndian.PutUint64(data[60:], uint64(n+1))
			}
			var sig [64]byte
			env.Read(sig[:])
			tx := types.NewTx(&types.LegacyTx{To: &to, Nonce: uint64(n), Gas: 200000 + uint64(j), GasPrice: big.NewInt(1), Data: data,
				V: big.NewInt(27 + int64(sig[0]&1)), R: new(big.Int).SetBytes(sig[:32]), S: new(big.Int).SetBytes(sig[32:])})
			raw, err := tx.MarshalBinary()
			require.NoError(t, err)
			b.Transactions = append(b.Transactions, raw)
		}
		out[i] = b
	}
	return out
}

type probeStep func(*SpanChannelOut, []*SingularBatch, int) (int, error)

func baselineStep(co *SpanChannelOut, batches []*SingularBatch, start int) (int, error) {
	if err := co.addSingularBatch(batches[start], uint64(start)); err != nil {
		return 0, err
	}
	return 1, nil
}

type probeResult struct {
	ends, frames                              []int
	calls, input, accepted, compressed, blobs int
	wire                                      bytes.Buffer
}

func packProbes(t testing.TB, step probeStep, batches []*SingularBatch, target uint64, spanLimit int) probeResult {
	var r probeResult
	spec := rollup.NewChainSpec(probeConfig())
	for i := 0; i < len(batches); {
		start := i
		co, err := NewSpanChannelOut(target, Brotli10, spec, WithMaxBlocksPerSpanBatch(spanLimit))
		require.NoError(t, err)
		binary.BigEndian.PutUint64(co.id[:8], uint64(start))
		clear(co.id[8:])
		c := &countingCompressor{ChannelCompressor: co.compressor}
		co.compressor = c
		for i < len(batches) && co.FullErr() == nil {
			n, err := step(co, batches, i)
			i += n
			if errors.Is(err, ErrCompressorFull) || errors.Is(err, ErrTooManyRLPBytes) {
				break
			}
			require.NoError(t, err)
			require.Positive(t, n)
		}
		require.Greater(t, i, start)
		require.NoError(t, co.Close())
		r.ends = append(r.ends, i)
		r.calls += c.calls
		r.input += c.input
		r.accepted += co.InputBytes()
		r.compressed += co.ReadyBytes()
		if i-start > 1 {
			require.LessOrEqual(t, uint64(co.ReadyBytes()), target)
		}
		before := r.blobs
		for {
			_, err = co.OutputFrame(&r.wire, probeFrameSize)
			r.blobs++
			if err == io.EOF {
				break
			}
			require.NoError(t, err)
		}
		r.frames = append(r.frames, r.blobs-before)
		co.DiscardCompressor()
	}
	return r
}

func BenchmarkProbeBaseline(b *testing.B) { benchmarkProbes(b, baselineStep) }

func benchmarkProbes(b *testing.B, step probeStep) {
	for _, kind := range []string{"reused", "diverse", "abrupt", "erc20", "mixed"} {
		b.Run(kind, func(b *testing.B) {
			batches := probeFixture(b, kind, 101, 100)
			b.ReportAllocs()
			var r probeResult
			for b.Loop() {
				r = packProbes(b, step, batches, probeTarget, 0)
			}
			b.ReportMetric(float64(r.calls), "probes/op")
			b.ReportMetric(float64(r.input), "probe-B/op")
			b.ReportMetric(float64(r.accepted), "accepted-B/op")
			b.ReportMetric(float64(r.input)/float64(r.accepted), "amplification")
			b.ReportMetric(float64(r.compressed), "compressed-B/op")
			b.ReportMetric(float64(r.blobs), "blobs/op")
			runtime.GC()
			var m runtime.MemStats
			runtime.ReadMemStats(&m)
			runtime.KeepAlive(batches)
			b.ReportMetric(float64(m.HeapAlloc), "live-B")
			b.Logf("ends=%v frames=%v wire=%x", r.ends, r.frames, sha256.Sum256(r.wire.Bytes()))
			verifyProbeFrames(b, &r, batches)
		})
	}
}

func verifyProbeFrames(t testing.TB, r *probeResult, batches []*SingularBatch) {
	wire := bytes.NewReader(r.wire.Bytes())
	cfg := probeConfig()
	i := 0
	for k, end := range r.ends {
		var stream bytes.Buffer
		var id ChannelID
		binary.BigEndian.PutUint64(id[:8], uint64(i))
		for n := 0; n < r.frames[k]; n++ {
			var f Frame
			require.NoError(t, f.UnmarshalBinary(wire))
			require.Equal(t, id, f.ID)
			require.Equal(t, uint16(n), f.FrameNumber)
			require.Equal(t, n+1 == r.frames[k], f.IsLast)
			stream.Write(f.Data)
		}
		read, err := BatchReader(&stream, rollup.NewChainSpec(cfg).MaxRLPBytesPerChannel(batches[i].Timestamp), true)
		require.NoError(t, err)
		for {
			data, err := read()
			if err == io.EOF {
				break
			}
			require.NoError(t, err)
			span, err := DeriveSpanBatch(data, cfg)
			require.NoError(t, err)
			for _, block := range span.Batches {
				require.Less(t, i, end)
				require.Equal(t, batches[i].Timestamp, block.Timestamp)
				require.Equal(t, batches[i].EpochNum, block.EpochNum)
				require.Equal(t, batches[i].Transactions, block.Transactions)
				i++
			}
		}
		require.Equal(t, end, i)
	}
	require.Equal(t, len(batches), i)
	require.Zero(t, wire.Len())
}
