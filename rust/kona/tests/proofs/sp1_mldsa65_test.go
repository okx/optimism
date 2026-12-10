package proofs_test

import (
	"bytes"
	"encoding/binary"
	"encoding/json"
	"math/big"
	"os"
	"path/filepath"
	"strconv"
	"testing"

	"github.com/ethereum-optimism/optimism/op-batcher/flags"
	"github.com/ethereum-optimism/optimism/op-chain-ops/genesis"
	actionHelpers "github.com/ethereum-optimism/optimism/op-e2e/actions/helpers"
	"github.com/ethereum-optimism/optimism/op-service/bigs"
	"github.com/ethereum-optimism/optimism/rust/kona/tests/proofs/helpers"
	"github.com/ethereum/go-ethereum/common"
	"github.com/ethereum/go-ethereum/common/hexutil"
	"github.com/ethereum/go-ethereum/core/types"
	"github.com/ethereum/go-ethereum/core/vm"
	"github.com/ethereum/go-ethereum/params"
	"github.com/stretchr/testify/require"
)

// Environment knobs for TestSP1RangeXLayerMLDSA65. The defaults are the baseline fixture: one
// measured L2 block (block 2) with 16 ML-DSA precompile calls, proven over the range 1 -> 2.
const (
	// Must be "1": the range ELF and executor were built with the xlayer-mldsa65 feature.
	envMLDSA65Enabled = "KONA_SP1_XLAYER_MLDSA65"
	// Number of measured L2 blocks after the deployment block (default 1).
	envMLDSA65Blocks = "KONA_SP1_MLDSA65_BLOCKS"
	// Number of ML-DSA precompile calls per measured block (default 16).
	envMLDSA65CallsPerBlock = "KONA_SP1_MLDSA65_CALLS_PER_BLOCK"
	// "1" runs only the native range core, for executors built without guest ELFs.
	envMLDSA65NativeOnly = "KONA_SP1_MLDSA65_NATIVE_ONLY"
)

const (
	mldsa65PublicKeyLen    = 1952
	mldsa65SignatureLen    = 3309
	mldsa65BaseGas         = 9000
	mldsa65GasPerWord      = 6
	mldsa65CallsBaseline   = 16
	mldsa65TxGasLimit      = 300_000
	mldsa65CallGasOverhead = 132
)

// The X Layer ML-DSA-65 precompile address (alloy_op_evm ML_DSA_PRECOMPILE_ADDRESS).
var mldsa65Address = common.HexToAddress("0x786c617965720000000000000000000000000100")

// mldsa65CallerRuntime copies calldata, STATICCALLs the ML-DSA precompile (PUSH20 mldsa65Address at
// offset 11), requires a 32-byte return, and logs the result word and the measured call gas delta.
// Both are committed by receiptsRoot.
var mldsa65CallerRuntime = common.FromHex("0x365f5f375a60205f365f73786c6179657200000000000000000000000001005afa156038575a90036020523d6020141560385760405fa0005b5f5ffd")

// The Wycheproof vectors shared with the alloy-op-evm unit tests; see the README next to the file.
var mldsa65VectorsPath = filepath.Join("..", "..", "..", "alloy-op-evm", "testdata", "wycheproof", "mldsa_65_verify_test.json")

// mldsa65Call is one ML-DSA precompile call: the precompile input and the expected verdict.
type mldsa65Call struct {
	name  string
	input []byte
	valid bool
}

// loadMLDSA65Vectors returns every distinct Wycheproof input with an empty context (the precompile
// ABI fixes the context to empty) encoded as `public_key || signature || message`, labelled by
// Wycheproof. Some vectors repeat an input; duplicates must carry the same label.
func loadMLDSA65Vectors(t actionHelpers.Testing) []mldsa65Call {
	raw, err := os.ReadFile(mldsa65VectorsPath)
	require.NoError(t, err)
	var suite struct {
		NumberOfTests int `json:"numberOfTests"`
		TestGroups    []struct {
			PublicKey string `json:"publicKey"`
			Tests     []struct {
				TcID   int    `json:"tcId"`
				Msg    string `json:"msg"`
				Sig    string `json:"sig"`
				Ctx    string `json:"ctx"`
				Result string `json:"result"`
			} `json:"tests"`
		} `json:"testGroups"`
	}
	require.NoError(t, json.Unmarshal(raw, &suite))

	var calls []mldsa65Call
	labels := make(map[string]bool)
	total := 0
	for _, group := range suite.TestGroups {
		for _, test := range group.Tests {
			total++
			if test.Ctx != "" {
				continue
			}
			require.Contains(t, []string{"valid", "invalid"}, test.Result, "tcId %d", test.TcID)
			input := append(append(common.FromHex(group.PublicKey), common.FromHex(test.Sig)...), common.FromHex(test.Msg)...)
			valid := test.Result == "valid"
			if label, ok := labels[string(input)]; ok {
				require.Equal(t, label, valid, "tcId %d repeats an input with a different label", test.TcID)
				continue
			}
			labels[string(input)] = valid
			calls = append(calls, mldsa65Call{
				name:  "tcId " + strconv.Itoa(test.TcID),
				input: input,
				valid: valid,
			})
		}
	}
	require.Equal(t, suite.NumberOfTests, total)
	require.NotEmpty(t, calls)
	return calls
}

// mldsa65Workload orders the calls for the measured blocks. The first 16 calls (the baseline) are a
// short input, the first 8 valid and the first 7 invalid vectors; the remaining vectors follow, then
// the list repeats, so enough blocks replay every distinct empty-context input.
func mldsa65Workload(vectors []mldsa65Call, n int) []mldsa65Call {
	ordered := []mldsa65Call{{name: "short input", input: []byte{0x01}}}
	var rest []mldsa65Call
	valid, invalid := 0, 0
	for _, call := range vectors {
		switch {
		case call.valid && valid < 8:
			valid++
			ordered = append(ordered, call)
		case !call.valid && invalid < 7:
			invalid++
			ordered = append(ordered, call)
		default:
			rest = append(rest, call)
		}
	}
	ordered = append(ordered, rest...)

	out := make([]mldsa65Call, n)
	for i := range out {
		out[i] = ordered[i%len(ordered)]
	}
	return out
}

func mldsa65RequiredGas(input []byte) uint64 {
	words := (max(0, len(input)-mldsa65PublicKeyLen-mldsa65SignatureLen) + 31) / 32
	return mldsa65BaseGas + mldsa65GasPerWord*uint64(words)
}

// mldsa65Oracle stands in for the ML-DSA precompile in the in-process Go reference sequencer. It answers from the
// Wycheproof labels rather than from any ML-DSA implementation, so the reference output root is
// independent of the Rust code under test, which must reproduce it natively and in the SP1 guest.
type mldsa65Oracle struct {
	valid map[string]bool
}

func (mldsa65Oracle) Name() string { return "MLDSA65VERIFY" }

func (mldsa65Oracle) RequiredGas(input []byte) uint64 { return mldsa65RequiredGas(input) }

func (o mldsa65Oracle) Run(input []byte) ([]byte, error) {
	out := make([]byte, 32)
	if o.valid[string(input)] {
		out[31] = 1
	}
	return out, nil
}

func envInt(t actionHelpers.Testing, name string, fallback int) int {
	value := os.Getenv(name)
	if value == "" {
		return fallback
	}
	n, err := strconv.Atoi(value)
	require.NoError(t, err, name)
	require.Positive(t, n, name)
	return n
}

// TestSP1RangeXLayerMLDSA65 replays an L2 range containing ML-DSA-65 precompile calls with the
// native range core and the SP1 range guest; both must reproduce the reference output root.
func TestSP1RangeXLayerMLDSA65(gt *testing.T) {
	if os.Getenv(envMLDSA65Enabled) != "1" || helpers.SP1RangeExecutorPath() == "" {
		gt.Skipf("requires %s=1 and KONA_SP1_RANGE_EXECUTOR_PATH pointing to an executor (and range ELF) built with the xlayer-mldsa65 feature", envMLDSA65Enabled)
	}
	matrix := helpers.NewMatrix[any]()
	matrix.AddTestCase("Verify", nil, helpers.ForkMatrix{helpers.Karst}, runSP1RangeMLDSA65, helpers.ExpectNoError())
	matrix.Run(gt)
}

func runSP1RangeMLDSA65(gt *testing.T, cfg *helpers.TestCfg[any]) {
	t := actionHelpers.NewDefaultTesting(gt)
	blocks := envInt(t, envMLDSA65Blocks, 1)
	callsPerBlock := envInt(t, envMLDSA65CallsPerBlock, mldsa65CallsBaseline)

	vectors := loadMLDSA65Vectors(t)
	oracle := mldsa65Oracle{valid: make(map[string]bool, len(vectors))}
	for _, call := range vectors {
		oracle.valid[string(call.input)] = call.valid
	}

	env := helpers.NewL2FaultProofEnv(t, cfg, helpers.NewTestParams(),
		helpers.NewBatcherCfg(func(c *actionHelpers.BatcherCfg) { c.DataAvailabilityType = flags.BlobsType }),
		func(dc *genesis.DeployConfig) { dc.L1PragueTimeOffset = ptr(hexutil.Uint64(0)) },
	)
	env.Engine.L2Chain().GetVMConfig().PrecompileOverrides = func(_ params.Rules, orig vm.PrecompiledContract, addr common.Address) vm.PrecompiledContract {
		if addr == mldsa65Address {
			return oracle
		}
		return orig
	}

	runtime := mldsa65CallerRuntime
	// Init code returns the runtime following its 12-byte prefix.
	initCode := append([]byte{0x60, byte(len(runtime)), 0x60, 0x0c, 0x60, 0x00, 0x39, 0x60, byte(len(runtime)), 0x60, 0x00, 0xf3}, runtime...)
	env.Alice.L2.ActResetTxOpts(t)
	env.Alice.L2.ActSetTxCalldata(initCode)(t)
	env.Alice.L2.ActMakeTx(t)
	env.Sequencer.ActL2StartBlock(t)
	env.Engine.ActL2IncludeTx(env.Alice.Address())(t)
	env.Sequencer.ActL2EndBlock(t)
	env.Alice.L2.ActCheckReceiptStatusOfLastTx(true)(t)
	contract := env.Alice.L2.LastTxReceipt(t).ContractAddress
	const agreedBlock = 1

	client := env.Engine.EthClient()
	chainID, err := client.ChainID(t.Ctx())
	require.NoError(t, err)
	nonce, err := client.PendingNonceAt(t.Ctx(), env.Alice.Address())
	require.NoError(t, err)

	workload := mldsa65Workload(vectors, blocks*callsPerBlock)
	accepted := 0
	for b := range blocks {
		calls := workload[b*callsPerBlock : (b+1)*callsPerBlock]
		env.Sequencer.ActL2StartBlock(t)
		txs := make([]*types.Transaction, 0, len(calls))
		for _, call := range calls {
			// Warm the precompile explicitly so the reference sequencer, which only knows it by override, and
			// the Rust EVM charge the same access cost.
			tx, err := types.SignNewTx(env.Alice.L2.Secret(), types.LatestSignerForChainID(chainID), &types.DynamicFeeTx{
				ChainID: chainID, Nonce: nonce, To: &contract, Gas: mldsa65TxGasLimit,
				GasFeeCap: big.NewInt(2_000_000_000), GasTipCap: big.NewInt(1_000_000),
				Data: call.input, AccessList: types.AccessList{{Address: mldsa65Address}},
			})
			require.NoError(t, err)
			require.NoError(t, client.SendTransaction(t.Ctx(), tx))
			env.Engine.ActL2IncludeTx(env.Alice.Address())(t)
			txs = append(txs, tx)
			nonce++
		}
		env.Sequencer.ActL2EndBlock(t)

		var txGas uint64
		for i, tx := range txs {
			receipt, err := client.TransactionReceipt(t.Ctx(), tx.Hash())
			require.NoError(t, err)
			require.Equal(t, types.ReceiptStatusSuccessful, receipt.Status, calls[i].name)
			require.Len(t, receipt.Logs, 1, calls[i].name)
			require.Len(t, receipt.Logs[0].Data, 64, calls[i].name)
			want := make([]byte, 32)
			if calls[i].valid {
				want[31] = 1
				accepted++
			}
			require.Equal(t, want, receipt.Logs[0].Data[:32], calls[i].name)
			// The GAS delta adds 132 gas for call setup, the warm STATICCALL, the branch and the
			// second GAS instruction.
			callDelta := binary.BigEndian.Uint64(receipt.Logs[0].Data[56:])
			require.Equal(t, mldsa65RequiredGas(calls[i].input)+mldsa65CallGasOverhead, callDelta, calls[i].name)
			txGas += receipt.GasUsed
		}
		head, err := client.BlockByNumber(t.Ctx(), nil)
		require.NoError(t, err)
		require.NotNil(t, head.Header().BlobGasUsed, "Karst records the DA footprint in the header")
		t.Logf("mldsa65 block=%d calls=%d tx_gas_sum=%d block_gas=%d block_limit=%d da_footprint=%d receipts_root=%s",
			head.NumberU64(), len(txs), txGas, head.GasUsed(), head.GasLimit(), *head.Header().BlobGasUsed, head.ReceiptHash())
	}
	t.Logf("mldsa65 workload blocks=%d calls=%d accepted=%d rejected=%d", blocks, len(workload), accepted, len(workload)-accepted)

	// Submit every frame of the channel, one L1 block each, then derive the safe chain.
	env.Batcher.ActBufferAll(t)
	env.Batcher.ActL2ChannelClose(t)
	for env.Batcher.L2ChannelOut != nil {
		env.Batcher.ActL2BatchSubmit(t)
		env.Miner.ActL1StartBlock(12)(t)
		env.Miner.ActL1IncludeTxByHash(env.Batcher.LastSubmitted.Hash())(t)
		env.Miner.ActL1EndBlock(t)
	}
	env.Miner.ActL1SafeNext(t)
	env.Miner.ActL1FinalizeNext(t)
	env.Sequencer.ActL1HeadSignal(t)
	env.Sequencer.ActL2PipelineFull(t)
	final := bigs.Uint64Strict(env.Engine.L2Chain().CurrentSafeBlock().Number)
	require.Equal(t, uint64(agreedBlock+blocks), final)

	// Prove the whole measured range from the deployment block, not only the last block.
	agreed, err := env.Sequencer.RollupClient().OutputAtBlock(t.Ctx(), agreedBlock)
	require.NoError(t, err)
	fromAgreed := func(f *helpers.FixtureInputs) {
		f.L2Head = agreed.BlockRef.Hash
		f.L2OutputRoot = common.Hash(agreed.OutputRoot)
	}

	env.RunSP1RangeProgram(t, final, helpers.ExpectNoError(), fromAgreed, helpers.WithSP1NativeCore())
	if os.Getenv(envMLDSA65NativeOnly) == "1" {
		t.Logf("%s=1: skipping the SP1 guest replay", envMLDSA65NativeOnly)
		return
	}
	env.RunSP1RangeProgram(t, final, helpers.ExpectNoError(), fromAgreed)
}

// Guards the vector file and the baseline workload composition.
func TestMLDSA65Workload(gt *testing.T) {
	t := actionHelpers.NewDefaultTesting(gt)
	vectors := loadMLDSA65Vectors(t)
	// 203 empty-context vectors, 196 distinct inputs.
	require.Len(t, vectors, 196)

	baseline := mldsa65Workload(vectors, mldsa65CallsBaseline)
	valid := 0
	for _, call := range baseline {
		if call.valid {
			valid++
		}
	}
	require.Equal(t, 8, valid)
	require.Equal(t, []byte{0x01}, baseline[0].input)
	require.Equal(t, uint64(mldsa65BaseGas), mldsa65RequiredGas(baseline[0].input))
	require.Equal(t, byte(0x73), mldsa65CallerRuntime[10], "PUSH20")
	require.Equal(t, mldsa65Address.Bytes(), mldsa65CallerRuntime[11:31], "caller runtime must call mldsa65Address")

	// One full cycle covers the short input and every distinct empty-context input exactly once.
	cycle := mldsa65Workload(vectors, len(vectors)+1)
	seen := make(map[string]bool, len(cycle))
	for _, call := range cycle {
		require.False(t, seen[string(call.input)], call.name)
		seen[string(call.input)] = true
	}
	require.True(t, bytes.Equal(cycle[0].input, mldsa65Workload(vectors, len(vectors)+2)[len(vectors)+1].input))
}
