package batcher

import (
	"context"
	"errors"
	"fmt"
	"io"
	"math"
	"slices"
	"sync"

	"github.com/ethereum-optimism/optimism/op-batcher/metrics"
	"github.com/ethereum-optimism/optimism/op-node/rollup"
	"github.com/ethereum-optimism/optimism/op-node/rollup/derive"
	"github.com/ethereum-optimism/optimism/op-service/bigs"
	"github.com/ethereum-optimism/optimism/op-service/eth"
	"github.com/ethereum-optimism/optimism/op-service/queue"
	"github.com/ethereum/go-ethereum/common"
	"github.com/ethereum/go-ethereum/core/types"
	"github.com/ethereum/go-ethereum/log"
)

var ErrReorg = errors.New("block does not extend existing chain")

type ChannelOutFactory func(cfg ChannelConfig, rollupCfg *rollup.Config) (derive.ChannelOut, error)

// channelManager stores a contiguous set of blocks & turns them into channels.
// Upon receiving tx confirmation (or a tx failure), it does channel error handling.
//
// For simplicity, it only creates a single pending channel at a time & waits for
// the channel to either successfully be submitted or timeout before creating a new
// channel.
// The submitter guards manager state with channelMgrMutex.
type channelManager struct {
	log         log.Logger
	metr        metrics.Metricer
	cfgProvider ChannelConfigProvider
	rollupCfg   *rollup.Config

	outFactory ChannelOutFactory

	// All blocks which are not yet safe
	blocks queue.Queue[SizedBlock]
	// Count the encoded blocks once, even after they move into channels.
	// Only pruning or clearing releases capacity. A deferred block is
	// fetched again after pruning, so retain just its size.
	retainedBytes     uint64
	loadingPaused     bool
	deferredBlockSize uint64
	// blockCursor is an index into blocks queue. It points at the next block
	// to build a channel with. blockCursor = len(blocks) is reserved for when
	// there are no blocks ready to build with.
	blockCursor int
	// The latest L1 block from all the L2 blocks in the most recently submitted channel.
	// Used to track channel duration timeouts.
	l1OriginLastSubmittedChannel eth.BlockID
	// The default ChannelConfig to use for the next channel
	defaultCfg ChannelConfig
	// last block hash - for reorg detection
	tip   common.Hash
	reorg bool // inhibit publication between detecting a fork and Clear

	// channel to write new block data to
	currentChannel *channel
	// channels to read frame data from, for writing batches onchain
	channelQueue []*channel
	// used to lookup channels by tx ID upon tx success / failure
	txChannels map[string]*channel
}

func NewChannelManager(log log.Logger, metr metrics.Metricer, cfgProvider ChannelConfigProvider, rollupCfg *rollup.Config) *channelManager {
	return &channelManager{
		log:         log,
		metr:        metr,
		cfgProvider: cfgProvider,
		defaultCfg:  cfgProvider.ChannelConfig(false),
		rollupCfg:   rollupCfg,
		outFactory:  NewChannelOut,
		txChannels:  make(map[string]*channel),
	}
}

func (s *channelManager) SetChannelOutFactory(outFactory ChannelOutFactory) {
	s.outFactory = outFactory
}

// Clear clears the entire state of the channel manager.
// It is intended to be used before launching op-batcher and after an L2 reorg.
func (s *channelManager) Clear(l1OriginLastSubmittedChannel eth.BlockID) {
	s.log.Trace("clearing channel manager state")
	// Drop the backing array as well: a length-zero queue can retain old block pointers.
	s.blocks = nil
	s.retainedBytes = 0
	s.loadingPaused = false
	s.deferredBlockSize = 0
	s.blockCursor = 0
	s.l1OriginLastSubmittedChannel = l1OriginLastSubmittedChannel
	s.tip = common.Hash{}
	s.reorg = false
	s.currentChannel = nil
	s.channelQueue = nil

	// This is particularly important because pendingDABytes metric controls throttling:
	s.metr.ClearAllStateMetrics()

	s.txChannels = make(map[string]*channel)
}

func (s *channelManager) pendingBlocks() int {
	return s.blocks.Len() - s.blockCursor
}

// TxFailed records a transaction as failed. It will attempt to resubmit the data
// in the failed transaction.
func (s *channelManager) TxFailed(_id txID) {
	id := _id.String()
	if channel, ok := s.txChannels[id]; ok {
		delete(s.txChannels, id)
		channel.TxFailed(id)
	} else {
		s.log.Warn("transaction from unknown channel marked as failed", "id", id)
	}
}

// TxConfirmed marks a transaction as confirmed on L1. Only if the channel timed out
// the channelManager's state is modified.
func (s *channelManager) TxConfirmed(_id txID, inclusionBlock eth.BlockID) {
	id := _id.String()
	if channel, ok := s.txChannels[id]; ok {
		delete(s.txChannels, id)
		if timedOut := channel.TxConfirmed(id, inclusionBlock); timedOut {
			s.log.Warn("channel timed out on chain", "channel_id", channel.ID(), "tx_id", id)
			s.handleChannelInvalidated(channel)
		}
	} else {
		s.log.Warn("transaction from unknown channel marked as confirmed", "id", id)
	}
	s.metr.RecordBatchTxSubmitted()
	s.log.Debug("marked transaction as confirmed", "id", id, "block", inclusionBlock)
}

// rewindToBlock updates the blockCursor to point at
// the block with the supplied hash, only if that block exists
// in the block queue and the blockCursor is ahead of it.
// Panics if the block is not in state.
func (s *channelManager) rewindToBlock(block eth.BlockID) {
	initialCursor := s.blockCursor
	idx := block.Number - bigs.Uint64Strict(s.blocks[0].Number())
	if s.blocks[idx].Hash() == block.Hash && idx < uint64(s.blockCursor) {
		s.blockCursor = int(idx)
	} else {
		panic("rewindToBlock: tried to rewind to nonexistent block")
	}

	// Ensure metrics stay in sync by re-adding blocks which the cursor rewound over
	for i := initialCursor - 1; i >= s.blockCursor; i-- {
		block, ok := s.blocks.PeekN(i)
		if !ok {
			panic("rewindToBlock: block not found at index " + fmt.Sprint(i))
		}
		s.metr.RecordL2BlockInPendingQueue(block.RawSize(), block.EstimatedDABytes())
	}
}

// handleChannelInvalidated rewinds the channelManager's blockCursor
// to point at the first block added to the provided channel,
// and removes the channel from the channelQueue, along with
// any channels which are newer than the provided channel.
func (s *channelManager) handleChannelInvalidated(c *channel) {
	// Trim provided channel and any newer channels:
	invalidatedChannelIdx := slices.Index(s.channelQueue, c)
	if invalidatedChannelIdx < 0 {
		return // already pruned
	}

	// Safe pruning may have removed a prefix while a receipt was in flight.
	// Skip empty channels and rewind only the remaining unsafe suffix.
	for _, ch := range s.channelQueue[invalidatedChannelIdx:] {
		if s.blockCursor == 0 || len(ch.blocks) == 0 {
			continue
		}
		first := eth.ToBlockID(ch.blocks[0])
		if first.Number < s.blocks[0].NumberU64() {
			first = eth.ToBlockID(s.blocks[0])
		}
		s.rewindToBlock(first)
		break
	}

	for i := invalidatedChannelIdx; i < len(s.channelQueue); i++ {
		s.log.Warn("Dropped channel",
			"id", s.channelQueue[i].ID(),
			"none_submitted", s.channelQueue[i].noneSubmitted(),
			"fully_submitted", s.channelQueue[i].isFullySubmitted(),
			"timed_out", s.channelQueue[i].isTimedOut(),
			"full_reason", s.channelQueue[i].FullErr(),
			"oldest_l2", s.channelQueue[i].OldestL2(),
			"newest_l2", s.channelQueue[i].LatestL2(),
		)
		// Remove the channel from the txChannels map
		for txID := range s.txChannels {
			if s.txChannels[txID] == s.channelQueue[i] {
				delete(s.txChannels, txID)
			}
		}
	}
	// A shortened slice still keeps its backing array alive. Release invalidated channels.
	clear(s.channelQueue[invalidatedChannelIdx:])
	s.channelQueue = s.channelQueue[:invalidatedChannelIdx]

	s.metr.RecordChannelQueueLength(len(s.channelQueue))

	// We want to start writing to a new channel, so reset currentChannel.
	s.currentChannel = nil
}

// nextTxData dequeues frames from the channel and returns them encoded in a transaction.
// It also updates the internal tx -> channels mapping
func (s *channelManager) nextTxData(channel *channel) (txData, error) {
	if channel == nil || !channel.HasTxData() {
		s.log.Trace("no next tx data")
		return txData{}, io.EOF
	}
	tx := channel.NextTxData()

	// update s.l1OriginLastSubmittedChannel so that the next
	// channel's duration timeout will trigger properly
	if channel.LatestL1Origin().Number > s.l1OriginLastSubmittedChannel.Number {
		s.l1OriginLastSubmittedChannel = channel.LatestL1Origin()
	}
	s.txChannels[tx.ID().String()] = channel
	return tx, nil
}

// channelPublisher holds the manager lock on entry and return. Only one
// publisher may run at a time, including while the lock is released.
type channelPublisher struct {
	*channelManager
	mu  *sync.Mutex
	ctx context.Context
}

// TxData returns the next tx data that should be submitted to L1.
//
// If the current channel is
// full, it only returns the remaining frames of this channel until it got
// successfully fully sent to L1. It returns io.EOF if there's no pending tx data.
//
// It will decide whether to switch DA type automatically.
// When switching DA type, the channelManager state will be rebuilt
// with a new ChannelConfig.
func (s *channelPublisher) TxData(l1Head eth.BlockID, isThrottling bool, pi pubInfo) (txData, error) {
	if s.reorg {
		return emptyTxData, ErrReorg
	}
	if err := s.ctx.Err(); err != nil {
		return emptyTxData, err
	}
	channel, err := s.getReadyChannel(l1Head, pi)
	if err != nil {
		return emptyTxData, err
	}
	// If the channel has already started being submitted,
	// return now and ensure no requeuing happens
	if !channel.noneSubmitted() {
		return s.nextTxData(channel)
	}

	// Call provider method to reassess optimal DA type
	newCfg := s.cfgProvider.ChannelConfig(isThrottling)

	// No change:
	if newCfg.UseBlobs == s.defaultCfg.UseBlobs {
		s.log.Debug("Recomputing optimal ChannelConfig: no need to switch DA type",
			"useBlobs", s.defaultCfg.UseBlobs)
		return s.nextTxData(channel)
	}

	// Change:
	s.log.Info("Recomputing optimal ChannelConfig: changing DA type and requeing blocks...",
		"useBlobsBefore", s.defaultCfg.UseBlobs,
		"useBlobsAfter", newCfg.UseBlobs)

	// Invalidate the channel so its blocks
	// get requeued:
	s.handleChannelInvalidated(channel)

	// Set the defaultCfg so new channels
	// pick up the new ChannelConfig
	s.defaultCfg = newCfg

	// Try again to get data to send on chain.
	channel, err = s.getReadyChannel(l1Head, pi)
	if err != nil {
		return emptyTxData, err
	}
	return s.nextTxData(channel)
}

// pubInfo is a struct that contains signal information sent on the publishSignal channel
type pubInfo struct {
	// forcePublish is set to true if the current channel should be force-closed and submitted now.
	forcePublish bool

	// ignoreMaxChannelDuration is set to true if we should keep the current channel open even if it's duration is exceeded.
	// For example, if we know there are more blocks to load and we want to pack those into the current channel before sending it.
	ignoreMaxChannelDuration bool
}

func (s *channelManager) firstWithTxData() *channel {
	for _, ch := range s.channelQueue {
		if ch.HasTxData() {
			return ch
		}
	}
	return nil
}

// getReadyChannel returns the next channel ready to submit data, or an error.
// It will create a new channel if necessary.
// If there is no data ready to send, it adds blocks from the block queue
// to the current channel and generates frames for it.
// Always returns nil and the io.EOF sentinel error when
// there is no channel with txData
// If forcePublish is true, it will force close channels and
// generate frames for them.
func (s *channelPublisher) getReadyChannel(l1Head eth.BlockID, pi pubInfo) (*channel, error) {
	if pi.forcePublish && s.currentChannel != nil && s.currentChannel.TotalFrames() == 0 {
		// Include the short group left pending by the previous pass.
		if n := s.currentChannel.deferred; n > 0 {
			if err := s.processPending(min(n, s.pendingBlocks()), l1Head, pi); err != nil {
				return nil, err
			}
		}
		s.log.Info("Force-closing channel and creating frames", "channel_id", s.currentChannel.ID())
		s.currentChannel.Close()
		if err := s.outputFrames(); err != nil {
			return nil, err
		}
	}

	firstWithTxData := s.firstWithTxData()
	dataPending := firstWithTxData != nil
	s.log.Debug("Requested tx data", "l1Head", l1Head, "txdata_pending", dataPending, "blocks_pending", s.blocks.Len())

	// Short circuit if there is pending tx data or the channel manager is closed
	if dataPending {
		return firstWithTxData, nil
	}

	// If there are pending blocks, add them to a channel.
	havePendingBlocks := s.pendingBlocks() > 0
	if havePendingBlocks {
		if err := s.ensureChannelWithSpace(l1Head); err != nil {
			return nil, err
		}
		if err := s.processPending(s.pendingBlocks(), l1Head, pi); err != nil {
			return nil, err
		}
	}

	// Nothing to flush if there's no open channel.
	if s.currentChannel == nil {
		return nil, io.EOF
	}

	// If no blocks were added this call and the channel is already full, its
	// frames were already produced by a prior call (and drained by the earlier
	// HasTxData check above). Skip re-running outputFrames on an already-closed
	// channel-out, which would error.
	if !havePendingBlocks && s.currentChannel.IsFull() {
		return nil, io.EOF
	}

	// A buffered catch-up signal may predate the pause. Once all available
	// blocks are packed, allow timeouts even if the remote backlog continues.
	draining := s.loadingPaused && s.pendingBlocks() == 0
	if !pi.ignoreMaxChannelDuration || draining {
		s.registerL1Block(l1Head)
	}

	// If no older channel can free capacity, finish this one even with
	// duration timeouts disabled, including partial singular channels.
	if draining && len(s.channelQueue) == 1 {
		s.currentChannel.Close()
	}

	if err := s.outputFrames(); err != nil {
		return nil, err
	}

	// A failure during the build may have rewound an earlier channel.
	if ch := s.firstWithTxData(); ch != nil {
		return ch, nil
	}

	return nil, io.EOF
}

// ensureChannelWithSpace ensures currentChannel is populated with a channel that has
// space for more data (i.e. channel.IsFull returns false). If currentChannel is nil
// or full, a new channel is created.
func (s *channelManager) ensureChannelWithSpace(l1Head eth.BlockID) error {
	if s.currentChannel != nil && !s.currentChannel.IsFull() {
		return nil
	}

	// We reuse the ChannelConfig from the last channel.
	// This will be reassessed at channel submission-time,
	// but this is our best guess at the appropriate values for now.
	cfg := s.defaultCfg

	channelOut, err := s.outFactory(cfg, s.rollupCfg)
	if err != nil {
		return fmt.Errorf("creating channel out: %w", err)
	}

	pc := newChannel(s.log, s.metr, cfg, s.rollupCfg, s.l1OriginLastSubmittedChannel.Number, channelOut)

	s.currentChannel = pc
	s.log.Info("Created channel",
		"id", pc.ID(),
		"l1Head", l1Head,
		"blocks_pending", s.pendingBlocks(),
		"l1OriginLastSubmittedChannel", s.l1OriginLastSubmittedChannel,
		"batch_type", cfg.BatchType,
		"compression_algo", cfg.CompressorConfig.CompressionAlgo,
		"target_num_frames", cfg.TargetNumFrames,
		"max_frame_size", cfg.MaxFrameSize,
		"use_blobs", cfg.UseBlobs,
	)
	s.metr.RecordChannelOpened(pc.ID(), s.pendingBlocks())

	s.channelQueue = append(s.channelQueue, pc)
	s.metr.RecordChannelQueueLength(len(s.channelQueue))
	s.log.Debug("Channel queue length", "length", len(s.channelQueue))

	return nil
}

// registerL1Block registers the given block at the current channel.
func (s *channelManager) registerL1Block(l1Head eth.BlockID) {
	s.currentChannel.CheckTimeout(l1Head.Number)
	s.log.Debug("new L1-block registered at channel builder",
		"l1Head", l1Head,
		"channel_full", s.currentChannel.IsFull(),
		"full_reason", s.currentChannel.FullErr(),
	)
}

// build transfers the encoder to a private builder. Only immutable block
// contents cross the unlock. Neither queue shares writable storage with the
// manager. Receipts still own the live frame cursor and may tighten timeout.
// A nil slice means output frames (including a potentially expensive Close).
func (s *channelPublisher) build(blocks []SizedBlock) ([]*derive.L1BlockInfo, error) {
	ch := s.currentChannel
	live := ch.ChannelBuilder
	hadBlocks := len(live.blocks) > 0
	work := *live
	work.blocks = nil
	work.frames = nil
	live.co = nil
	var infos []*derive.L1BlockInfo
	var err error
	func() {
		s.mu.Unlock()
		defer s.mu.Lock()
		if blocks != nil {
			infos, err = work.addBlocks(s.ctx, blocks)
		} else {
			err = work.OutputFrames()
		}
	}()

	// Clear, pruning and timeout invalidation never reinstall a removed
	// channel. A prefix prune can shift the cursor, so validate by identity.
	if s.currentChannel != ch {
		return nil, io.EOF
	}
	if s.reorg {
		s.handleChannelInvalidated(ch)
		return nil, ErrReorg
	}
	if hadBlocks && s.blockCursor == 0 {
		// All previously accepted blocks became safe during close or add.
		s.handleChannelInvalidated(ch)
		return nil, io.EOF
	}
	// An encoder cannot undo an interrupted write. Rebuild unpublished
	// channels on cancellation. Keep previously sent frames retryable.
	if cancel := s.ctx.Err(); cancel != nil && live.TotalFrames() == 0 {
		s.handleChannelInvalidated(ch)
		return nil, cancel
	}
	var full *ChannelFullError
	if err != nil && (blocks == nil || !errors.As(err, &full)) {
		s.handleChannelInvalidated(ch)
		return nil, err
	}
	for i, block := range blocks {
		next, ok := s.blocks.PeekN(s.blockCursor + i)
		if !ok || next.Block != block.Block {
			// The block being encoded was itself pruned.
			s.handleChannelInvalidated(ch)
			return nil, io.EOF
		}
	}
	work.frameCursor = live.frameCursor
	if live.timeout != 0 {
		work.updateTimeout(live.timeout, live.timeoutReason)
	}
	work.blocks = append(live.blocks, work.blocks...)
	work.frames = append(live.frames, work.frames...)
	*live = work
	return infos, err
}

// Keep at most one short probe window pending across passes. These blocks
// still belong to the bounded loading queue and can be pruned normally.
func (s *channelPublisher) probeCount(remaining int, flush bool) int {
	span, ok := s.currentChannel.co.(spanProber)
	if !ok {
		return 1
	}
	limit := span.ProbeBlockLimit()
	const maxProbeBytes = 12 << 20
	var size uint64
	for i := 0; i < min(limit, remaining); i++ {
		next := s.blocks[s.blockCursor+i].Size()
		if next > maxProbeBytes-size {
			return max(i, 1)
		}
		size += next
	}
	if remaining < limit && !flush && !s.loadingPaused {
		return 0
	}
	return min(limit, remaining)
}

// processPending processes the pending prefix at entry. Later appends remain
// queued for the next pass. Commit each block and its metrics together.
func (s *channelPublisher) processPending(remaining int, head eth.BlockID, pi pubInfo) error {
	ch := s.currentChannel
	ch.deferred = 0
	var added int
	var latest eth.L2BlockRef
	for remaining > 0 {
		if err := s.ctx.Err(); err != nil {
			return err
		}
		// Adding the first block can introduce a sequencing deadline.
		due := !pi.ignoreMaxChannelDuration && ch.timeout != 0 && head.Number >= ch.timeout
		count := s.probeCount(remaining, pi.forcePublish || due)
		if count == 0 {
			ch.deferred = remaining
			break
		}
		// Never take the live queue across the unlock. Pruning clears its slots.
		blocks := slices.Clone(s.blocks[s.blockCursor : s.blockCursor+count])
		infos, err := s.build(blocks)
		var full *ChannelFullError
		if err == io.EOF || errors.Is(err, ErrReorg) {
			return err
		}
		if err != nil && !errors.As(err, &full) {
			return fmt.Errorf("adding block[%d] to channel builder: %w", s.blockCursor, err)
		}
		if errors.Is(err, derive.ErrTooManyRLPBytes) && ch.InputBytes() == 0 {
			// An empty channel cannot make progress on a protocol-oversized
			// first block. Leave it queued and never publish empty frames.
			s.handleChannelInvalidated(ch)
			return fmt.Errorf("first block exceeds channel RLP limit: %w", err)
		}
		for i, info := range infos {
			block := blocks[i]
			s.blockCursor++
			added++
			remaining--
			latest = l2BlockRefFromBlockAndL1Info(block.Block, info)
			s.metr.RecordL2BlockInChannel(block.RawSize(), block.EstimatedDABytes())
			s.log.Debug("Added block to channel", "id", ch.ID(), "block", eth.ToBlockID(block))
		}
		if ch.IsFull() {
			break
		}
	}
	s.metr.RecordL2BlocksAdded(latest, added, s.pendingBlocks(), ch.InputBytes(), ch.ReadyBytes())
	return nil
}

// outputFrames generates frames for the current channel, and computes and logs the compression ratio
func (s *channelPublisher) outputFrames() error {
	_, err := s.build(nil)
	if err == io.EOF || errors.Is(err, ErrReorg) {
		return err
	}
	if err != nil {
		return fmt.Errorf("creating frames with channel builder: %w", err)
	}
	if !s.currentChannel.IsFull() {
		return s.ctx.Err()
	}

	inBytes, outBytes := s.currentChannel.InputBytes(), s.currentChannel.OutputBytes()
	s.metr.RecordChannelClosed(
		s.currentChannel.ID(),
		s.pendingBlocks(),
		s.currentChannel.TotalFrames(),
		inBytes,
		outBytes,
		s.currentChannel.FullErr(),
	)

	var comprRatio float64
	if inBytes > 0 {
		comprRatio = float64(outBytes) / float64(inBytes)
	}

	logger := s.log
	if span, ok := s.currentChannel.co.(*derive.SpanChannelOut); ok {
		stats := span.CompressionStats()
		logger = logger.With("compression_calls", stats.Calls, "compression_input_bytes", stats.InputBytes,
			"accepted_rlp_bytes", stats.AcceptedBytes, "compression_elapsed", stats.Elapsed, "compression_amplification", stats.Amplification())
	}
	logger.Info("Channel closed",
		"id", s.currentChannel.ID(),
		"blocks_pending", s.pendingBlocks(),
		"block_cursor", s.blockCursor,
		"blocks_len", s.blocks.Len(),
		"num_frames", s.currentChannel.TotalFrames(),
		"input_bytes", inBytes,
		"output_bytes", outBytes,
		"oldest_l1_origin", s.currentChannel.OldestL1Origin(),
		"l1_origin", s.currentChannel.LatestL1Origin(),
		"oldest_l2", s.currentChannel.OldestL2(),
		"latest_l2", s.currentChannel.LatestL2(),
		"full_reason", s.currentChannel.FullErr(),
		"compr_ratio", comprRatio,
	)

	s.currentChannel.ChannelBuilder.co.DiscardCompressor() // Free up memory by discarding the compressor

	return s.ctx.Err()
}

// fitsRetainedBytes permits one oversized block on an empty queue to ensure
// progress. Use the full encoded block size, including deposits and headers.
func (s *channelManager) fitsRetainedBytes(limit, size uint64) bool {
	return limit == 0 || len(s.blocks) == 0 ||
		(s.retainedBytes < limit && size <= limit-s.retainedBytes)
}

// Compute floor(3*limit/4) without overflowing when the limit is near MaxUint64.
func belowResumeThreshold(used, limit uint64) bool {
	return limit == 0 || used <= limit/4*3+(limit%4)*3/4
}

// updateLoadingPause runs under channelMgrMutex after admission or pruning.
// Both limits must recover and a previously deferred block must fit.
func (s *channelManager) updateLoadingPause(cfg *BatcherConfig) {
	count := uint64(len(s.blocks))
	if s.loadingPaused && (!belowResumeThreshold(count, cfg.MaxRetainedBlocks) ||
		!belowResumeThreshold(s.retainedBytes, cfg.MaxRetainedBytes)) {
		return
	}
	paused := (cfg.MaxRetainedBlocks > 0 && count >= cfg.MaxRetainedBlocks) ||
		!s.fitsRetainedBytes(cfg.MaxRetainedBytes, s.deferredBlockSize)
	if paused != s.loadingPaused {
		s.log.Info("L2 loading backpressure changed", "paused", paused, "retained_blocks", len(s.blocks),
			"retained_bytes", s.retainedBytes, "deferred_block_bytes", s.deferredBlockSize)
		s.loadingPaused = paused
	}
	if !paused {
		s.deferredBlockSize = 0
	}
}

func (s *channelManager) extendsTip(block *types.Block) bool {
	return s.tip == (common.Hash{}) || s.tip == block.ParentHash()
}

// AddL2Block adds an L2 block to the internal blocks queue. It returns ErrReorg
// if the block does not extend the last block loaded into the state. If no
// blocks were added yet, the parent hash check is skipped.
func (s *channelManager) AddL2Block(block *types.Block) error {
	if !s.extendsTip(block) {
		s.reorg = true
		return ErrReorg
	}

	b := ToSizedBlock(block)
	s.metr.RecordL2BlockInPendingQueue(b.RawSize(), b.EstimatedDABytes())
	s.blocks.Enqueue(b)
	s.retainedBytes += block.Size()
	s.tip = block.Hash()

	return nil
}

func l2BlockRefFromBlockAndL1Info(block *types.Block, l1info *derive.L1BlockInfo) eth.L2BlockRef {
	return eth.L2BlockRef{
		Hash:           block.Hash(),
		Number:         block.NumberU64(),
		ParentHash:     block.ParentHash(),
		Time:           block.Time(),
		L1Origin:       eth.BlockID{Hash: l1info.BlockHash, Number: l1info.Number},
		SequenceNumber: l1info.SequenceNumber,
	}
}

var ErrPendingAfterClose = errors.New("pending channels remain after closing channel-manager")

// PruneSafeBlocks dequeues the provided number of blocks from the internal blocks queue
func (s *channelManager) PruneSafeBlocks(num int) {
	discardedBlocks, ok := s.blocks.DequeueN(int(num))
	if !ok {
		panic("tried to prune more blocks than available")
	}
	for _, block := range discardedBlocks {
		s.retainedBytes -= block.Size()
	}
	s.blockCursor -= int(num)
	if s.blockCursor < 0 {
		// This is a rare edge case where a block is loaded and pruned before it gets into a channel.
		// This may happen if a previous batcher instance build a channel with that block
		// which was confirmed _after_ the current batcher pulled it from the sequencer.
		numDiscardedPendingBlocks := -1 * s.blockCursor
		for i := num - numDiscardedPendingBlocks; i < num; i++ {
			s.metr.RecordPendingBlockPruned(
				discardedBlocks[i].RawSize(),
				discardedBlocks[i].EstimatedDABytes())
		}
		s.blockCursor = 0
	}
	// Metrics above still need the removed blocks. Only release their references afterwards.
	clear(discardedBlocks)
}

// PruneChannels dequeues the provided number of channels from the internal channels queue
func (s *channelManager) PruneChannels(num int) {
	clearCurrentChannel := false
	for i := 0; i < num; i++ {
		for id := range s.channelQueue[i].pendingTransactions {
			delete(s.txChannels, id)
		}
		if s.channelQueue[i] == s.currentChannel {
			clearCurrentChannel = true
		}
	}
	// The retained suffix shares this array; clear the removed pointer slots before reslicing.
	clear(s.channelQueue[:num])
	s.channelQueue = s.channelQueue[num:]
	// The safe head may split the oldest surviving channel. Drop its
	// duplicate block references too, retaining the frames for retries.
	if len(s.channelQueue) > 0 && len(s.blocks) > 0 {
		ch := s.channelQueue[0]
		firstUnsafe := s.blocks[0].NumberU64()
		for len(ch.blocks) > 0 && ch.blocks[0].NumberU64() < firstUnsafe {
			ch.blocks[0] = SizedBlock{}
			ch.blocks = ch.blocks[1:]
		}
	}
	s.metr.RecordChannelQueueLength(len(s.channelQueue))
	if clearCurrentChannel {
		s.currentChannel = nil
	}
}

// PendingDABytes returns the current number of bytes pending to be written to the DA layer (from blocks fetched from L2
// but not yet in a channel).
func (s *channelManager) PendingDABytes() int64 {
	f := s.metr.PendingDABytes()
	if f >= math.MaxInt64 {
		return math.MaxInt64
	}
	if f <= math.MinInt64 {
		return math.MinInt64
	}
	return int64(f)
}

func (m *channelManager) LastStoredBlock() eth.BlockID {
	if m.blocks.Len() == 0 {
		return eth.BlockID{}
	}
	return eth.ToBlockID(m.blocks[m.blocks.Len()-1])
}

func (s *channelManager) UnsafeDABytes() int64 {
	return s.unsafeBytesInPendingBlocks() + s.unsafeBytesInOpenChannels() + s.unsafeBytesInClosedChannels()
}

func (s *channelManager) unsafeBytesInPendingBlocks() int64 {
	var bytesNotYetInChannels int64
	for _, block := range s.blocks[s.blockCursor:] {
		bytesNotYetInChannels += int64(block.EstimatedDABytes())
	}
	return bytesNotYetInChannels
}

func (s *channelManager) unsafeBytesInOpenChannels() int64 {
	// In theory, an open channel can provide accurate estimate of
	// the DA bytes in the channel so far. However, in practice,
	// the compressors we use can only provide such an estimate in a
	// way which leads to a worse compression ratio. So increased
	// observability actually hurts the bottom line.
	// Therefore, for now just use a block-by-block estimate which should match
	// the estimate for the blocks before they were added.
	var bytesInOpenChannels int64
	for _, channel := range s.channelQueue {
		if channel.TotalFrames() == 0 {
			for _, block := range channel.ChannelBuilder.blocks {
				bytesInOpenChannels += int64(block.EstimatedDABytes())
			}
		}
	}
	return bytesInOpenChannels
}

func (s *channelManager) unsafeBytesInClosedChannels() int64 {
	var bytesInClosedChannels int64
	for _, channel := range s.channelQueue {
		if channel.TotalFrames() > 0 {
			bytesInClosedChannels += int64(channel.OutputBytes())
		}
	}
	return bytesInClosedChannels
}
