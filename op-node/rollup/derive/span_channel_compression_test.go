package derive

import (
	"bytes"
	"encoding/binary"
	"errors"
	"io"
	"math/big"
	"math/rand"
	"testing"

	"github.com/ethereum-optimism/optimism/op-node/rollup"
	"github.com/ethereum-optimism/optimism/op-service/eth"
	"github.com/ethereum/go-ethereum/common"
	"github.com/ethereum/go-ethereum/core/types"
	"github.com/stretchr/testify/require"
)

type countingCompressor struct {
	ChannelCompressor
	calls, input int
}

func (c *countingCompressor) Write(p []byte) (int, error) {
	c.calls++
	c.input += len(p)
	return c.ChannelCompressor.Write(p)
}

// Synthetic legacy transactions with deterministic signature fields. These
// exercise the span encoder, not execution or signature verification.
func compressionBatches(t testing.TB, blocks, txs, size int) []*SingularBatch {
	rng := rand.New(rand.NewSource(1376))
	to := common.Address{1}
	batches := make([]*SingularBatch, blocks)
	for i := range batches {
		batch := &SingularBatch{Timestamp: rollupCfg.Genesis.L2Time + uint64(i)*rollupCfg.BlockTime}
		for j := 0; j < txs; j++ {
			nonce := uint64(i*txs + j)
			data := bytes.Repeat([]byte{0xab}, size)
			if size == 68 {
				clear(data)
				copy(data, common.FromHex("0xa9059cbb"))
				rng.Read(data[16:36])
				binary.BigEndian.PutUint64(data[60:], nonce+1)
			}
			var sig [64]byte
			rng.Read(sig[:])
			tx := types.NewTx(&types.LegacyTx{To: &to, Nonce: nonce, Gas: 200000, GasPrice: big.NewInt(1), Data: data,
				V: big.NewInt(27), R: new(big.Int).SetBytes(sig[:32]), S: new(big.Int).SetBytes(sig[32:])})
			raw, err := tx.MarshalBinary()
			require.NoError(t, err)
			batch.Transactions = append(batch.Transactions, raw)
		}
		batches[i] = batch
	}
	return batches
}

func BenchmarkSpanBrotli10(b *testing.B) {
	const frameSize = eth.MaxBlobDataSize - 1
	for _, tc := range []struct {
		name              string
		blocks, txs, size int
		target            uint64
	}{
		{"Repeated5476", 8, 32, 5476, frameSize - FrameV0OverHeadSize},
		{"Repeated5476Rollback", 8, 32, 5476, 13000},
		{"ERC20", 20, 100, 68, frameSize - FrameV0OverHeadSize},
	} {
		b.Run(tc.name, func(b *testing.B) {
			batches := compressionBatches(b, tc.blocks, tc.txs, tc.size)
			spec := rollup.NewChainSpec(&rollupCfg)
			b.ReportAllocs()
			var calls, input, output, blobs int
			for b.Loop() {
				calls, input, output, blobs = 0, 0, 0, 0
				for i := 0; i < len(batches); {
					co, err := NewSpanChannelOut(tc.target, Brotli10, spec)
					if err != nil {
						b.Fatal(err)
					}
					c := &countingCompressor{ChannelCompressor: co.compressor}
					co.compressor = c
					for i < len(batches) && co.FullErr() == nil {
						err = co.addSingularBatch(batches[i], uint64(i))
						if errors.Is(err, ErrCompressorFull) {
							break
						}
						if err != nil {
							b.Fatal(err)
						}
						i++
					}
					if err = co.Close(); err != nil {
						b.Fatal(err)
					}
					calls += c.calls
					input += c.input
					for {
						var frame bytes.Buffer
						_, err = co.OutputFrame(&frame, frameSize)
						blobs++
						output += frame.Len()
						if err == io.EOF {
							break
						}
						if err != nil {
							b.Fatal(err)
						}
					}
				}
			}
			b.ReportMetric(float64(calls), "compressions/op")
			b.ReportMetric(float64(input), "compressed-input-B/op")
			b.ReportMetric(float64(output), "framed-B/op")
			b.ReportMetric(float64(blobs), "blobs/op")
		})
	}
}

// A fresh close at a large target is the reference for the exact bytes of
// the accepted prefix, including version, frame boundaries and final flag.
func TestSpanCompressionReuse(t *testing.T) {
	for _, algo := range []CompressionAlgo{Brotli10, Zlib} {
		t.Run(string(algo), func(t *testing.T) {
			batches := compressionBatches(t, 4, 2, 5476)
			makeChannel := func(target uint64) (*SpanChannelOut, *countingCompressor) {
				co, err := NewSpanChannelOut(target, algo, rollup.NewChainSpec(&rollupCfg), WithMaxBlocksPerSpanBatch(2))
				require.NoError(t, err)
				co.id = ChannelID{}
				c := &countingCompressor{ChannelCompressor: co.compressor}
				co.compressor = c
				return co, c
			}
			drain := func(co *SpanChannelOut) []byte {
				var frames bytes.Buffer
				for {
					_, err := co.OutputFrame(&frames, 93)
					if err == io.EOF {
						return frames.Bytes()
					}
					require.NoError(t, err)
				}
			}
			ref, refCount := makeChannel(1 << 30)
			for i, b := range batches[:2] {
				require.NoError(t, ref.addSingularBatch(b, uint64(i)))
			}
			require.NoError(t, ref.Close())
			require.Equal(t, 1, refCount.calls)
			size := uint64(ref.ReadyBytes())
			expected := drain(ref)
			for _, mode := range []string{"close", "exact", "rollback"} {
				t.Run(mode, func(t *testing.T) {
					target := size + 1
					if mode == "exact" {
						target = size
					}
					co, c := makeChannel(target)
					for i, b := range batches[:2] {
						require.NoError(t, co.addSingularBatch(b, uint64(i)))
					}
					require.Equal(t, 2, c.calls)
					if mode == "rollback" {
						require.ErrorIs(t, co.addSingularBatch(batches[2], 2), ErrCompressorFull)
						require.Equal(t, 3, c.calls)
					}
					if mode == "close" {
						require.NoError(t, co.FullErr())
						require.Zero(t, co.ReadyBytes())
					} else {
						require.ErrorIs(t, co.FullErr(), ErrCompressorFull)
					}
					calls := c.calls
					require.NoError(t, co.Close())
					require.Equal(t, calls, c.calls)
					require.Equal(t, ref.InputBytes(), co.InputBytes())
					require.Equal(t, expected, drain(co))
					co.DiscardCompressor()
					require.Nil(t, co.rollback)
					require.NoError(t, co.Reset())
					require.NoError(t, co.addSingularBatch(batches[0], 0))
					require.NoError(t, co.Close())
					require.NotEmpty(t, drain(co))
				})
			}
		})
	}
}

func TestSpanCompressionSkippedPrefix(t *testing.T) {
	batches := compressionBatches(t, 3, 1, 5476)
	batches[1].Transactions = nil
	batches[2].Transactions = compressionBatches(t, 1, 10, 68)[0].Transactions
	co, err := NewSpanChannelOut(300, Brotli10, rollup.NewChainSpec(&rollupCfg))
	require.NoError(t, err)
	c := &countingCompressor{ChannelCompressor: co.compressor}
	co.compressor = c
	require.NoError(t, co.addSingularBatch(batches[0], 0))
	require.NoError(t, co.addSingularBatch(batches[1], 1))
	require.Equal(t, 1, c.calls)
	expected, err := NewChannelCompressor(Brotli10)
	require.NoError(t, err)
	_, err = expected.Write(co.activeRLP().Bytes())
	require.NoError(t, err)
	require.NoError(t, expected.Close())
	require.ErrorIs(t, co.addSingularBatch(batches[2], 2), ErrCompressorFull)
	require.NoError(t, co.Close())
	require.Equal(t, 3, c.calls)
	stats := co.CompressionStats()
	require.Equal(t, uint64(c.calls), stats.Calls)
	require.Equal(t, uint64(c.input), stats.InputBytes)
	require.Equal(t, co.InputBytes(), stats.AcceptedBytes)
	require.Greater(t, stats.Amplification(), float64(2))
	require.Equal(t, expected.GetCompressed().Bytes(), co.compressor.GetCompressed().Bytes())
}

func TestSpanRLPOverflowReusesFinalizedPrefix(t *testing.T) {
	co, batches := SpanChannelAndBatches(t, 120000, 1, Brotli10)
	// Model a sealed span at the exact RLP limit. No candidate may replace it.
	limit := int(co.chainSpec.MaxRLPBytesPerChannel(batches[0].Timestamp))
	co.rlp[0] = bytes.NewBuffer(make([]byte, limit))
	co.rlp[1] = bytes.NewBuffer(make([]byte, limit))
	co.sealedRLPBytes = limit
	c := &countingCompressor{ChannelCompressor: co.compressor}
	co.compressor = c
	require.NoError(t, co.compress())
	require.NoError(t, co.FullErr())
	before := bytes.Clone(c.GetCompressed().Bytes())
	require.ErrorIs(t, co.addSingularBatch(batches[0], 0), ErrTooManyRLPBytes)
	require.NoError(t, co.Close())
	require.Equal(t, 1, c.calls)
	require.Equal(t, limit, co.InputBytes())
	require.Equal(t, before, c.GetCompressed().Bytes())
}
