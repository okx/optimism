package derive

import (
	"bytes"
	"context"
	"io"
	"testing"

	"github.com/ethereum-optimism/optimism/op-node/rollup"
	"github.com/stretchr/testify/require"
)

func candidateStep(co *SpanChannelOut, batches []*SingularBatch, start int) (int, error) {
	n := min(co.ProbeBlockLimit(), len(batches)-start)
	if n == 1 {
		return baselineStep(co, batches, start)
	}
	group := make([]probeBlock, n)
	for i := range group {
		group[i] = probeBlock{batches[start+i], uint64(start + i)}
	}
	return co.addProbeGroup(context.Background(), group)
}

func BenchmarkProbeCandidate(b *testing.B) { benchmarkProbes(b, candidateStep) }

func TestSpanProbeDifferential(t *testing.T) {
	for _, kind := range []string{"reused", "abrupt", "mixed", "diverse", "erc20"} {
		t.Run(kind, func(t *testing.T) {
			batches := probeFixture(t, kind, 24, 16)
			target := uint64(350000)
			if kind == "erc20" {
				target = 13000
			}
			if kind == "diverse" {
				target = 20000
			} // first block must make progress
			ref := packProbes(t, baselineStep, batches, target, 11)
			got := packProbes(t, candidateStep, batches, target, 11)
			verifyProbeFrames(t, &got, batches)
			require.Equal(t, ref.ends, got.ends)
			require.Equal(t, ref.blobs, got.blobs)
			require.True(t, bytes.Equal(ref.wire.Bytes(), got.wire.Bytes()))
			if kind == "reused" {
				require.Less(t, got.calls, ref.calls)
			}
		})
	}
}

// A deliberately non-monotone oracle indexed by the RLP of each prefix.
// This lets the test distinguish a sequential scan from a binary search.
type prefixCompressor struct {
	ChannelCompressor
	sizes map[int]int
	seen  []int
}

func (c *prefixCompressor) Write(p []byte) (int, error) {
	size := c.sizes[len(p)]
	c.seen = append(c.seen, size)
	c.GetCompressed().Reset()
	c.GetCompressed().Write(bytes.Repeat([]byte{byte(size)}, size))
	return len(p), nil
}
func (c *prefixCompressor) Close() error { return nil }

func TestSpanProbeReplay(t *testing.T) {
	batches := probeFixture(t, "reused", 5, 1)
	spec := rollup.NewChainSpec(probeConfig())
	ref, err := NewSpanChannelOut(1<<30, Zlib, spec)
	require.NoError(t, err)
	var lengths []int
	for i, b := range batches {
		require.NoError(t, ref.addSingularBatch(b, uint64(i)))
		lengths = append(lengths, ref.InputBytes())
	}
	for _, tc := range []struct {
		name        string
		sizes, seen []int
		accepted    int
		reject      bool
	}{
		{"first-rejected", []int{30, 201, 180, 190, 205}, []int{30, 205, 201}, 1, true},
		{"interior-rejected", []int{30, 150, 201, 180, 205}, []int{30, 205, 150, 201}, 2, true},
		{"exact", []int{30, 200, 201, 180, 205}, []int{30, 205, 200}, 2, false},
		{"endpoint-fits", []int{30, 201, 180, 190, 195}, []int{30, 195}, 5, false},
	} {
		t.Run(tc.name, func(t *testing.T) {
			co, err := NewSpanChannelOut(200, Zlib, spec)
			require.NoError(t, err)
			oracle := &prefixCompressor{ChannelCompressor: co.compressor, sizes: map[int]int{}}
			for i, l := range lengths {
				oracle.sizes[l] = tc.sizes[i]
			}
			count := &countingCompressor{ChannelCompressor: oracle}
			co.compressor = count
			require.NoError(t, co.addSingularBatch(batches[0], 0))
			require.Equal(t, 4, co.ProbeBlockLimit())
			n, err := candidateStep(co, batches, 1)
			if tc.reject {
				require.ErrorIs(t, err, ErrCompressorFull)
			} else {
				require.NoError(t, err)
			}
			require.Equal(t, tc.accepted, n+1)
			require.Equal(t, tc.accepted, co.spanBatch.GetBlockCount())
			require.NoError(t, co.Close())
			require.Equal(t, tc.seen, oracle.seen)
			size := tc.sizes[n]
			require.Equal(t, bytes.Repeat([]byte{byte(size)}, size), co.compressor.GetCompressed().Bytes())
			stats := co.CompressionStats()
			require.Equal(t, lengths[n], stats.AcceptedBytes)
			require.Equal(t, uint64(count.calls), stats.Calls)
			require.Equal(t, uint64(count.input), stats.InputBytes)
			require.Equal(t, float64(count.input)/float64(lengths[n]), stats.Amplification())
			require.Positive(t, stats.Elapsed)
			_, err = co.OutputFrame(new(bytes.Buffer), 1024)
			require.ErrorIs(t, err, io.EOF)
			co.DiscardCompressor()
			require.Equal(t, stats, co.CompressionStats())
			require.NoError(t, co.Reset())
			require.Equal(t, SpanCompressionStats{}, co.CompressionStats())
			require.Zero(t, co.CompressionStats().Amplification())
			require.Equal(t, 1, co.ProbeBlockLimit())
		})
	}
}

func TestSpanProbeRLPOverflow(t *testing.T) {
	batches := compressionBatches(t, 3, 1, 4<<20)
	co, err := NewSpanChannelOut(100000, Zlib, rollup.NewChainSpec(&rollupCfg))
	require.NoError(t, err)
	require.NoError(t, co.addSingularBatch(batches[0], 0))
	require.GreaterOrEqual(t, co.ProbeBlockLimit(), 2)
	n, err := candidateStep(co, batches, 1)
	require.ErrorIs(t, err, ErrTooManyRLPBytes)
	require.Equal(t, 1, n)
	require.NoError(t, co.Close())
	require.Equal(t, uint64(2), co.CompressionStats().Calls)
	ref, err := NewSpanChannelOut(1<<30, Zlib, rollup.NewChainSpec(&rollupCfg))
	require.NoError(t, err)
	for i, b := range batches[:2] {
		require.NoError(t, ref.addSingularBatch(b, uint64(i)))
	}
	require.NoError(t, ref.Close())
	require.Equal(t, ref.compressor.GetCompressed().Bytes(), co.compressor.GetCompressed().Bytes())
}
