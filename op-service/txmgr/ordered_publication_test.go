package txmgr

import (
	"context"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/ethereum/go-ethereum/common"
	"github.com/ethereum/go-ethereum/core"
	"github.com/ethereum/go-ethereum/core/types"
	"github.com/stretchr/testify/require"
)

func orderedPublicationHarness(t *testing.T) *testHarness {
	cfg := configWithNumConfs(1)
	cfg.OrderedPublication = true
	cfg.WaitForNonceGap = true
	cfg.ReceiptQueryInterval = time.Millisecond
	cfg.RebroadcastInterval.Store(0)
	cfg.ResubmissionTimeout.Store(int64(time.Hour))
	return newTestHarnessWithConfig(t, cfg)
}

// Exercise both public entry points. A rejected predecessor must retain its
// publication turn across retries. A canceled follower must neither sign nor
// send, and must not reset the predecessor's allocated nonce.
func TestOrderedPublicationWaitsForAdmission(t *testing.T) {
	testSendVariants(t, func(t *testing.T, send testSendVariantsFn) {
		h := orderedPublicationHarness(t)
		ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
		defer cancel()
		blocked := make(chan struct{})
		release := make(chan struct{})
		var attempts atomic.Int64
		var unexpected atomic.Int64
		h.backend.setTxSender(func(ctx context.Context, tx *types.Transaction) error {
			if tx.Nonce() != startingNonce {
				unexpected.Add(1)
				return core.ErrNonceTooHigh
			}
			if attempts.Add(1) == 1 {
				return core.ErrNonceTooHigh
			}
			close(blocked)
			select {
			case <-release:
				hash := tx.Hash()
				h.backend.mine(&hash, tx.GasFeeCap(), tx.BlobGasFeeCap())
				return nil
			case <-ctx.Done():
				return ctx.Err()
			}
		})
		result := make(chan error, 1)
		go func() {
			_, err := send(ctx, h, h.createTxCandidate())
			result <- err
		}()
		select {
		case <-blocked:
		case <-ctx.Done():
			t.Fatal("predecessor did not reach its retry")
		}

		follower, stop := context.WithTimeout(ctx, 100*time.Millisecond)
		defer stop()
		receipt, err := send(follower, h, h.createTxCandidate())
		require.ErrorIs(t, err, context.DeadlineExceeded)
		require.Nil(t, receipt)
		require.Zero(t, unexpected.Load())
		h.mgr.nonceLock.RLock()
		nonce := h.mgr.nonce
		if nonce != nil {
			value := *nonce
			nonce = &value
		}
		h.mgr.nonceLock.RUnlock()
		require.NotNil(t, nonce)
		require.EqualValues(t, startingNonce, *nonce)
		close(release)
		select {
		case err := <-result:
			require.NoError(t, err)
		case <-ctx.Done():
			t.Fatal("predecessor did not complete")
		}
	})
}

// Pool acceptance, not receipt confirmation, releases the next nonce. Use the
// actual bounded Queue, withhold mining, and require both transactions to reach
// the backend before producing either receipt.
func TestOrderedPublicationDoesNotWaitForConfirmation(t *testing.T) {
	t.Run("dynamic", func(t *testing.T) { testOrderedPublicationQueue(t, false) })
	t.Run("blob2+1", func(t *testing.T) { testOrderedPublicationQueue(t, true) })
}

func testOrderedPublicationQueue(t *testing.T, blobs bool) {
	h := orderedPublicationHarness(t)
	// Public SendAsync prepares KZG proofs synchronously. Allow proof setup
	// time under the race detector rather than using a short admission deadline.
	ctx, cancel := context.WithTimeout(context.Background(), time.Minute)
	defer cancel()
	first, second := h.createTxCandidate(), h.createTxCandidate()
	if blobs {
		first, second = h.createBlobTxCandidate(), h.createBlobTxCandidate()
		second.Blobs = second.Blobs[:1]
	}
	queue := NewQueue[int](ctx, h.mgr, 2)
	receipts := make(chan TxReceipt[int], 2)
	accepted := make(chan *types.Transaction, 2)
	h.backend.setTxSender(func(_ context.Context, tx *types.Transaction) error {
		accepted <- tx
		return nil
	})
	sent := make(chan struct{})
	go func() {
		queue.Send(0, first, receipts)
		queue.Send(1, second, receipts)
		close(sent)
	}()

	var transactions []*types.Transaction
	for range 2 {
		select {
		case tx := <-accepted:
			transactions = append(transactions, tx)
		case <-ctx.Done():
			t.Fatal("publication waited for a confirmation")
		}
	}
	require.EqualValues(t, startingNonce, transactions[0].Nonce())
	require.EqualValues(t, startingNonce+1, transactions[1].Nonce())
	if blobs {
		require.Len(t, transactions[0].BlobHashes(), 2)
		require.Len(t, transactions[1].BlobHashes(), 1)
	}
	select {
	case <-receipts:
		t.Fatal("a receipt was returned before mining")
	default:
	}
	for _, tx := range transactions {
		hash := tx.Hash()
		h.backend.mine(&hash, tx.GasFeeCap(), tx.BlobGasFeeCap())
	}
	for range 2 {
		select {
		case r := <-receipts:
			require.NoError(t, r.Err)
			require.NotNil(t, r.Receipt)
		case <-ctx.Done():
			t.Fatal("confirmed queue did not complete")
		}
	}
	<-sent
	require.NoError(t, queue.Wait())
}

func TestOrderedPublicationFailureReleasesTurn(t *testing.T) {
	testSendVariants(t, func(t *testing.T, send testSendVariantsFn) {
		h := orderedPublicationHarness(t)
		h.cfg.WaitForNonceGap = false
		h.cfg.MaxRetries = 0
		var calls atomic.Int64
		h.backend.setTxSender(func(_ context.Context, tx *types.Transaction) error {
			if calls.Add(1) == 1 {
				return core.ErrNonceTooHigh
			}
			hash := tx.Hash()
			h.backend.mine(&hash, tx.GasFeeCap(), tx.BlobGasFeeCap())
			return nil
		})
		ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
		defer cancel()
		_, err := send(ctx, h, h.createTxCandidate())
		require.ErrorIs(t, err, core.ErrNonceTooHigh)
		receipt, err := send(ctx, h, h.createTxCandidate())
		require.NoError(t, err)
		require.NotNil(t, receipt)
	})
}

// Preparation errors and configured send timeouts must also release a turn.
func TestOrderedPublicationPreparationCancellation(t *testing.T) {
	testSendVariants(t, func(t *testing.T, send testSendVariantsFn) {
		h := orderedPublicationHarness(t)
		original := h.cfg.Signer
		var once sync.Once
		ctx, cancel := context.WithCancel(context.Background())
		defer cancel()
		h.cfg.Signer = func(ctx context.Context, _ common.Address, _ *types.Transaction) (*types.Transaction, error) {
			once.Do(cancel)
			return nil, ctx.Err()
		}
		_, err := send(ctx, h, h.createTxCandidate())
		require.ErrorIs(t, err, context.Canceled)
		h.cfg.Signer = original
		h.backend.setTxSender(func(_ context.Context, tx *types.Transaction) error {
			hash := tx.Hash()
			h.backend.mine(&hash, tx.GasFeeCap(), tx.BlobGasFeeCap())
			return nil
		})
		ctx, cancel = context.WithTimeout(context.Background(), 5*time.Second)
		defer cancel()
		receipt, err := send(ctx, h, h.createTxCandidate())
		require.NoError(t, err)
		require.NotNil(t, receipt)
	})
}

func TestOrderedPublicationSendTimeout(t *testing.T) {
	testSendVariants(t, func(t *testing.T, send testSendVariantsFn) {
		h := orderedPublicationHarness(t)
		release, err := h.mgr.acquirePublicationTurn(context.Background())
		require.NoError(t, err)
		defer release()
		h.cfg.TxSendTimeout = 20 * time.Millisecond
		ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
		defer cancel()
		receipt, err := send(ctx, h, h.createTxCandidate())
		require.ErrorIs(t, err, context.DeadlineExceeded)
		require.Nil(t, receipt)
		require.Nil(t, h.mgr.nonce)
	})
}
