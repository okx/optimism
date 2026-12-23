package derive

import (
	"bytes"
	"crypto/rand"
	"fmt"
	"io"
	"math/big"
	"time"

	"github.com/ethereum/go-ethereum/core/types"
	"github.com/ethereum/go-ethereum/rlp"

	"github.com/ethereum-optimism/optimism/op-node/rollup"
)

type SpanChannelOut struct {
	id ChannelID
	// Frame ID of the next frame to emit. Increment after emitting
	frame uint64
	// rlp is the encoded, uncompressed data of the channel. length must be less than MAX_RLP_BYTES_PER_CHANNEL
	// it is a double buffer to allow us to "undo" the last change to the RLP structure when the target size is exceeded
	rlp [2]*bytes.Buffer
	// rlpIndex is the index of the current rlp buffer
	rlpIndex int
	// lastCompressedRLPSize tracks the *uncompressed* size of the last RLP buffer that was compressed
	// it is used to measure the growth of the RLP buffer when adding a new batch to optimize compression
	lastCompressedRLPSize int
	// compressedActive means the compressor holds the finalized encoding of
	// activeRLP. Size alone cannot identify a buffer after a span rewrite.
	compressedActive bool
	// At most one previous, below-target output for an exact rollback.
	rollback []byte
	// the compressor for the channel
	compressor      ChannelCompressor
	compressionAlgo CompressionAlgo
	discarded       bool
	finalInputBytes int
	stats           SpanCompressionStats
	probeGrowth     int
	// target is the target size of the compressed data
	target uint64
	// closed indicates if the channel is closed
	closed bool
	// full indicates if the channel is full
	full error
	// spanBatch is the batch being built, which immutably holds genesis timestamp and chain ID, but otherwise can be reset
	spanBatch *SpanBatch

	// maxBlocksPerSpanBatch is an optional limit on the number of blocks per span batch.
	// If non-zero, a new span batch will be started after the current span batch has
	// reached this maximum.
	maxBlocksPerSpanBatch int

	// sealedRLPBytes stores the sealed number of input RLP bytes. This is used when maxBlocksPerSpanBatch is non-zero
	// to seal full span batches (that have reached the max block count) in the rlp slices.
	sealedRLPBytes int

	chainSpec *rollup.ChainSpec

	// for testing purposes, this can be overridden to modify the raw span batch
	// before rlp encoding.
	rawSpanBatchRLPEncoder func(*RawSpanBatch) rlp.Encoder
}

func (co *SpanChannelOut) ID() ChannelID {
	return co.id
}

func (co *SpanChannelOut) setRandomID() error {
	_, err := rand.Read(co.id[:])
	return err
}

type SpanChannelOutOption func(co *SpanChannelOut)

func WithMaxBlocksPerSpanBatch(maxBlock int) SpanChannelOutOption {
	return func(co *SpanChannelOut) {
		co.maxBlocksPerSpanBatch = maxBlock
	}
}

func withRawSpanBatchMod(mod func(*RawSpanBatch) *RawSpanBatch) SpanChannelOutOption {
	return func(co *SpanChannelOut) {
		co.rawSpanBatchRLPEncoder = func(rsb *RawSpanBatch) rlp.Encoder {
			cpy := *rsb // create at least a shallow copy...
			return NewBatchData(mod(&cpy))
		}
	}
}

func TestWithContractCreationBitsMod(mod func(*big.Int) *big.Int) SpanChannelOutOption {
	return withRawSpanBatchMod(func(rsb *RawSpanBatch) *RawSpanBatch {
		rsb.txs.contractCreationBits = mod(rsb.txs.contractCreationBits)
		return rsb
	})
}

func NewSpanChannelOut(targetOutputSize uint64, compressionAlgo CompressionAlgo, chainSpec *rollup.ChainSpec, opts ...SpanChannelOutOption) (*SpanChannelOut, error) {
	c := &SpanChannelOut{
		id:              ChannelID{},
		frame:           0,
		spanBatch:       NewSpanBatch(chainSpec.L2GenesisTime(), chainSpec.L2ChainID()),
		rlp:             [2]*bytes.Buffer{{}, {}},
		target:          targetOutputSize,
		compressionAlgo: compressionAlgo,
		chainSpec:       chainSpec,

		// default rlp encoder for raw span batches
		rawSpanBatchRLPEncoder: func(rsb *RawSpanBatch) rlp.Encoder {
			return NewBatchData(rsb)
		},
	}
	var err error
	if err = c.setRandomID(); err != nil {
		return nil, err
	}

	if c.compressor, err = NewChannelCompressor(compressionAlgo); err != nil {
		return nil, err
	}

	for _, opt := range opts {
		opt(c)
	}

	return c, nil
}

func (co *SpanChannelOut) DiscardCompressor() {
	// Only discard once every compressed byte has been copied into frames.
	if co.discarded || (!co.closed && co.full == nil) || co.compressor.Len() != 0 {
		return
	}
	co.finalInputBytes = co.InputBytes()
	co.rollback = nil
	co.compressedActive = false
	co.compressor = nil
	co.rlp = [2]*bytes.Buffer{{}, {}}
	co.resetSpanBatch()
	co.discarded = true
}

func (co *SpanChannelOut) Reset() error {
	if co.discarded {
		compressor, err := NewChannelCompressor(co.compressionAlgo)
		if err != nil {
			return err
		}
		co.compressor = compressor
		co.discarded = false
		co.finalInputBytes = 0
	}
	co.closed = false
	co.full = nil
	co.frame = 0
	co.sealedRLPBytes = 0
	co.rlp[0].Reset()
	co.rlp[1].Reset()
	co.lastCompressedRLPSize = 0
	co.stats = SpanCompressionStats{}
	co.probeGrowth = 0
	co.compressedActive = false
	co.rollback = nil
	co.compressor.Reset()
	co.resetSpanBatch()
	// setting the new randomID is the only part of the reset that can fail
	return co.setRandomID()
}

func (co *SpanChannelOut) resetSpanBatch() {
	co.spanBatch = NewSpanBatch(co.spanBatch.GenesisTimestamp, co.spanBatch.ChainID)
}

// activeRLP returns the active RLP buffer using the current rlpIndex
func (co *SpanChannelOut) activeRLP() *bytes.Buffer {
	return co.rlp[co.rlpIndex]
}

// inactiveRLP returns the inactive RLP buffer using the current rlpIndex
func (co *SpanChannelOut) inactiveRLP() *bytes.Buffer {
	return co.rlp[(co.rlpIndex+1)%2]
}

// swapRLP switches the active and inactive RLP buffers by modifying the rlpIndex
func (co *SpanChannelOut) swapRLP() {
	co.rlpIndex = (co.rlpIndex + 1) % 2
}

// AddBlock adds a block to the channel. It returns the block's L1BlockInfo
// and an error if there is a problem adding the block. The only sentinel error
// that it returns is ErrTooManyRLPBytes. If this error is returned, the channel
// should be closed and a new one should be made.
func (co *SpanChannelOut) AddBlock(rollupCfg *rollup.Config, block *types.Block) (*L1BlockInfo, error) {
	if co.closed {
		return nil, ErrChannelOutAlreadyClosed
	}

	batch, l1Info, err := BlockToSingularBatch(rollupCfg, block)
	if err != nil {
		return nil, fmt.Errorf("converting block to batch: %w", err)
	}
	return l1Info, co.addSingularBatch(batch, l1Info.SequenceNumber)
}

// addSingularBatch adds a SingularBatch to the channel, compressing the data if necessary.
// if the new batch would make the channel exceed the target size, the last batch is reverted,
// and the previous compressed output is restored or rebuilt
// if the input is too small to need compression, data is accumulated but not compressed
func (co *SpanChannelOut) addSingularBatch(batch *SingularBatch, seqNum uint64) error {
	// sentinel error for closed or full channel
	if co.closed {
		return ErrChannelOutAlreadyClosed
	}
	if err := co.FullErr(); err != nil {
		return err
	}

	co.ensureOpenSpanBatch()
	// update the SpanBatch with the SingularBatch
	if err := co.spanBatch.AppendSingularBatch(batch, seqNum); err != nil {
		return fmt.Errorf("failed to append SingularBatch to SpanBatch: %w", err)
	}
	return co.finishSpan(batch.Timestamp, false)
}

// finishSpan encodes the open span into the inactive buffer. A forced probe
// checks the exact output even if the ordinary raw-growth heuristic would skip.
func (co *SpanChannelOut) finishSpan(timestamp uint64, force bool) error {
	// convert Span batch to RawSpanBatch
	rawSpanBatch, err := co.spanBatch.ToRawSpanBatch()
	if err != nil {
		return fmt.Errorf("failed to convert SpanBatch into RawSpanBatch: %w", err)
	}

	// switch to the other buffer and truncate it for new use
	// (the RLP buffer which is being made inactive holds the RLP encoded span batch(es)
	// just before the new batch was added)
	previousCompressed := co.compressedActive
	co.compressedActive = false
	co.swapRLP()
	active := co.activeRLP()
	active.Truncate(co.sealedRLPBytes)
	if err = rlp.Encode(active, co.rawSpanBatchRLPEncoder(rawSpanBatch)); err != nil {
		return fmt.Errorf("failed to encode RawSpanBatch into bytes: %w", err)
	}

	// Fjord increases the max RLP bytes per channel. Activation of this change in the derivation pipeline
	// is dependent on the timestamp of the L1 block that this channel got included in. So using the timestamp
	// of the current batch guarantees that this channel will be included in an L1 block with a timestamp well after
	// the Fjord activation.
	maxRLPBytesPerChannel := co.chainSpec.MaxRLPBytesPerChannel(timestamp)
	if active.Len() > int(maxRLPBytesPerChannel) {

		// if active size exceeds MaxRLPBytesPerChannel we revert the last batch
		// without disturbing an already finalized previous output
		co.swapRLP()
		co.compressedActive = previousCompressed
		if err = co.compress(); err != nil {
			return err
		}
		return fmt.Errorf("could not take %d bytes as replacement of channel of %d bytes, max is %d. err: %w",
			active.Len(), co.inactiveRLP().Len(), maxRLPBytesPerChannel, ErrTooManyRLPBytes)
	}

	// if the compressed data *plus* the new rlp data is under the target size, return early
	// this optimizes out cases where the compressor will obviously come in under the target size
	rlpGrowth := active.Len() - co.lastCompressedRLPSize
	if !force && uint64(co.compressor.Len()+rlpGrowth) < co.target {
		return nil
	}

	// The size probe resets the compressor. Save its bytes only when they
	// encode exactly the preceding state, never an older skipped prefix.
	if previousCompressed {
		co.rollback = append(co.rollback[:0], co.compressor.GetCompressed().Bytes()...)
	}
	// we must compress the data to check if we've met or exceeded the target size
	if err = co.compress(); err != nil {
		return err
	}

	// if the channel is now full, either return the compressed data, or the compressed previous data
	if err := co.FullErr(); err != nil {
		// if it's the first singular batch/block of the channel, it *must* fit in
		if co.sealedRLPBytes == 0 && co.spanBatch.GetBlockCount() == 1 {
			return nil
		}

		// if we just perfectly filled up the channel, also return nil to retain block
		if uint64(co.compressor.Len()) == co.target {
			return nil
		}

		// if there is more than one batch in the channel, we revert the last batch
		// while retaining the full error from the rejected candidate.
		co.swapRLP()
		if previousCompressed {
			out := co.compressor.GetCompressed()
			out.Reset()
			_, _ = out.Write(co.rollback)
			co.lastCompressedRLPSize = co.activeRLP().Len()
			return err
		}
		co.compressedActive = false
		if cerr := co.compress(); cerr != nil {
			return cerr
		}
		// return the full error
		return err
	}

	return nil
}

func (co *SpanChannelOut) ensureOpenSpanBatch() {
	if co.maxBlocksPerSpanBatch == 0 || co.spanBatch.GetBlockCount() < co.maxBlocksPerSpanBatch {
		return
	}
	// we assume that the full span batch has been written to the last active rlp buffer
	active, inactive := co.activeRLP(), co.inactiveRLP()
	if inactive.Len() > active.Len() {
		panic("inactive rlp unexpectedly larger")
	}
	co.sealedRLPBytes = active.Len()
	// Copy active to inactive rlp buffer so both have the same sealed state
	// and resetting by truncation works as intended.
	inactive.Reset()
	// err is guaranteed to always be nil
	_, _ = inactive.Write(active.Bytes())
	co.resetSpanBatch()
}

// compress compresses the active RLP buffer and checks if the compressed data is over the target size.
// it resets all the compression buffers because Span Batches aren't meant to be compressed incrementally.
func (co *SpanChannelOut) compress() error {
	if co.compressedActive {
		return nil
	}
	start := time.Now()
	co.stats.Calls++
	co.stats.InputBytes += uint64(co.activeRLP().Len())
	defer func() { co.stats.Elapsed += time.Since(start) }()
	co.compressor.Reset()
	// we write Bytes() of the active RLP to the compressor, so the active RLP's
	// buffer is not advanced as a ReadWriter, making it possible to later use
	// Truncate().
	rlpBytes := co.activeRLP().Bytes()
	if _, err := co.compressor.Write(rlpBytes); err != nil {
		return err
	}
	if err := co.compressor.Close(); err != nil {
		return err
	}
	co.lastCompressedRLPSize = len(rlpBytes)
	co.compressedActive = true
	co.checkFull()
	return nil
}

// SpanCompressionStats counts actual compressor passes, including rejected
// probes and rollback recompressions. Cache hits do not add work.
type SpanCompressionStats struct {
	Calls, InputBytes uint64
	AcceptedBytes     int
	Elapsed           time.Duration
}

func (s SpanCompressionStats) Amplification() float64 {
	if s.AcceptedBytes == 0 {
		return 0
	}
	return float64(s.InputBytes) / float64(s.AcceptedBytes)
}

// CompressionStats remains available after DiscardCompressor.
func (co *SpanChannelOut) CompressionStats() SpanCompressionStats {
	stats := co.stats
	stats.AcceptedBytes = co.InputBytes()
	return stats
}

// InputBytes returns the total amount of RLP-encoded input bytes.
func (co *SpanChannelOut) InputBytes() int {
	if co.discarded {
		return co.finalInputBytes
	}
	return co.activeRLP().Len()
}

// ReadyBytes returns the total amount of compressed bytes that are ready to be output.
// Span Channel Out does not provide early output, so this will always be 0 until the channel is closed or full
func (co *SpanChannelOut) ReadyBytes() int {
	if co.discarded {
		return 0
	}
	if co.closed || co.FullErr() != nil {
		return co.compressor.Len()
	}
	return 0
}

// Flush implements the Channel Out
// Span Channel Out manages the flushing of the compressor internally, so this is a no-op
func (co *SpanChannelOut) Flush() error {
	return nil
}

// checkFull sets the full error if the compressed data is over the target size.
// the error is only set once, and the channel is considered full from that point on
func (co *SpanChannelOut) checkFull() {
	// if the channel is already full, don't update further
	if co.full != nil {
		return
	}
	if uint64(co.compressor.Len()) >= co.target {
		co.full = ErrCompressorFull
	}
}

func (co *SpanChannelOut) FullErr() error {
	return co.full
}

func (co *SpanChannelOut) Close() error {
	if co.closed {
		return ErrChannelOutAlreadyClosed
	}
	co.closed = true
	// if the channel was already full,
	// the compressor is already flushed and closed
	if co.FullErr() != nil {
		return nil
	}
	// if this channel is not full, we need to compress the last batch
	// this also flushes/closes the compressor
	return co.compress()
}

// OutputFrame writes a frame to w with a given max size and returns the frame
// number.
// Use `ReadyBytes`, `Flush`, and `Close` to modify the ready buffer.
// Returns an error if the `maxSize` < FrameV0OverHeadSize.
// Returns io.EOF when the channel is closed & there are no more frames.
// Returns nil if there is still more buffered data.
// Returns an error if it ran into an error during processing.
func (co *SpanChannelOut) OutputFrame(w *bytes.Buffer, maxSize uint64) (uint16, error) {
	// Check that the maxSize is large enough for the frame overhead size.
	if maxSize < FrameV0OverHeadSize {
		return 0, ErrMaxFrameSizeTooSmall
	}

	if co.discarded {
		return 0, io.EOF
	}
	f := createEmptyFrame(co.id, co.frame, co.ReadyBytes(), co.closed, maxSize)

	if _, err := io.ReadFull(co.compressor.GetCompressed(), f.Data); err != nil {
		return 0, err
	}

	if err := f.MarshalBinary(w); err != nil {
		return 0, err
	}

	co.frame += 1
	fn := f.FrameNumber
	if f.IsLast {
		return fn, io.EOF
	} else {
		return fn, nil
	}
}
