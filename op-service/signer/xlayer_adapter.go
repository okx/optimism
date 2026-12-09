package signer

import (
	"context"
	"fmt"
	"math/big"
	"time"

	"github.com/ethereum-optimism/optimism/op-service/log"
	"github.com/ethereum/go-ethereum/common"
	"github.com/ethereum/go-ethereum/core/types"

	xlayerkms "github.com/ethereum-optimism/optimism/op-service/xlayer/kms"
)

// XLayerSignerClient implements SignerClient interface using XLayer remote signing service
type XLayerSignerClient struct {
	logger log.Logger
	client *XLayerRemoteClient
	config XLayerConfig
}

// NewXLayerSignerClient creates a new XLayer signing client
func NewXLayerSignerClient(logger log.Logger, config XLayerConfig) (*XLayerSignerClient, error) {
	client := NewXLayerRemoteClient(logger, config)

	return &XLayerSignerClient{
		logger: logger,
		client: client,
		config: config,
	}, nil
}

func (s *XLayerSignerClient) SignTransaction(ctx context.Context, chainId *big.Int, from common.Address, tx *types.Transaction) (*types.Transaction, error) {
	s.logger.Debug("XLayer remote signing transaction",
		"type", tx.Type(),
		"nonce", tx.Nonce(),
		"to", tx.To(),
		"value", tx.Value(),
		"gas", tx.Gas(),
		"chainId", chainId)

	expectedFrom := common.HexToAddress(s.config.Address)
	if from != expectedFrom {
		return nil, fmt.Errorf("signing address mismatch: expected %s, got %s", expectedFrom.Hex(), from.Hex())
	}

	signedTx, err := s.client.SignTransaction(ctx, chainId, from, tx)
	if err != nil {
		return nil, fmt.Errorf("XLayer remote signing failed: %w", err)
	}

	s.logger.Info("XLayer remote signing completed",
		"txHash", signedTx.Hash().Hex(),
		"type", signedTx.Type())

	return signedTx, nil
}

func (s *XLayerSignerClient) SignBlockPayload(ctx context.Context, args *BlockPayloadArgs) ([65]byte, error) {
	return [65]byte{}, fmt.Errorf("XLayer signer does not support block payload signing")
}

func (s *XLayerSignerClient) SignBlockPayloadV2(ctx context.Context, args *BlockPayloadArgsV2) ([65]byte, error) {
	return [65]byte{}, fmt.Errorf("XLayer signer does not support block payload signing V2")
}

func (s *XLayerSignerClient) Close() {
	if s.client != nil {
		s.client.Close()
	}
}

// XLayerCLIConfig contains CLI configuration for XLayer remote signer
type XLayerCLIConfig struct {
	Enabled       bool   `json:"enabled"`
	Endpoint      string `json:"endpoint"`
	Address       string `json:"address"`
	UserID        int    `json:"userId"`
	Symbol        int    `json:"symbol"`
	ProjectSymbol int    `json:"projectSymbol"`
	OperateSymbol int    `json:"operateSymbol"`
	OperateAmount string `json:"operateAmount"`
	SysFrom       int    `json:"sysFrom"`
	AccessKey     string `json:"accessKey"`
	SecretKey     string `json:"secretKey"`
	Timeout       string `json:"timeout"`
}

// NewXLayerCLIConfig creates a new XLayer CLI configuration with default values
func NewXLayerCLIConfig() XLayerCLIConfig {
	return XLayerCLIConfig{
		Enabled:       false,
		Symbol:        2882, // Default value for devnet
		ProjectSymbol: 3011,
		OperateSymbol: 2,
		OperateAmount: "0",
		SysFrom:       3,
		Timeout:       "30s",
	}
}

// Check validates the XLayer configuration
func (c XLayerCLIConfig) Check() error {
	if !c.Enabled {
		return nil
	}

	if c.Endpoint == "" {
		return fmt.Errorf("XLayer endpoint is required when enabled")
	}

	if c.Address == "" {
		return fmt.Errorf("XLayer address is required when enabled")
	}

	if c.AccessKey == "" {
		return fmt.Errorf("XLayer access key is required when enabled")
	}

	if c.SecretKey == "" {
		return fmt.Errorf("XLayer secret key is required when enabled")
	}

	return nil
}

// ResolveKMS resolves kms:<keyname> references in AccessKey and SecretKey.
// Values without the kms: prefix pass through unchanged. ToXLayerConfig calls
// this on its local copy, so every consumer that goes through the conversion —
// which is all of them, via NewXLayerSignerClientFromConfig — gets resolved
// credentials without any hook in upstream code.
func (c *XLayerCLIConfig) ResolveKMS() error {
	var err error
	c.AccessKey, err = xlayerkms.MaybeResolve(c.AccessKey)
	if err != nil {
		return fmt.Errorf("xlayer-signer.access-key: %w", err)
	}
	c.SecretKey, err = xlayerkms.MaybeResolve(c.SecretKey)
	if err != nil {
		return fmt.Errorf("xlayer-signer.secret-key: %w", err)
	}
	return nil
}

// ToXLayerConfig converts CLI config to XLayerConfig
func (c XLayerCLIConfig) ToXLayerConfig() (XLayerConfig, error) {
	if err := c.Check(); err != nil {
		return XLayerConfig{}, err
	}

	// Resolve kms:<keyname> credential references on this local copy, after
	// validation and just before the values are consumed. Keeping the KMS hook
	// here — the single chokepoint every consumer converts through — is what
	// lets op-batcher, op-proposer and friends stay entirely untouched.
	if err := c.ResolveKMS(); err != nil {
		return XLayerConfig{}, fmt.Errorf("failed to resolve xlayer signer credentials from KMS: %w", err)
	}

	timeout, err := time.ParseDuration(c.Timeout)
	if err != nil {
		timeout = 30 * time.Second
	}

	return XLayerConfig{
		Endpoint:       c.Endpoint,
		Address:        c.Address,
		UserID:         c.UserID,
		Symbol:         c.Symbol,
		ProjectSymbol:  c.ProjectSymbol,
		OperateSymbol:  c.OperateSymbol,
		OperateAmount:  c.OperateAmount,
		SysFrom:        c.SysFrom,
		RequestSignURI: "/priapi/v1/assetonchain/ecology/ecologyOperate",
		QuerySignURI:   "/priapi/v1/assetonchain/ecology/querySignDataByOrderNo",
		AccessKey:      c.AccessKey,
		SecretKey:      c.SecretKey,
		Timeout:        timeout,
	}, nil
}

// NewXLayerSignerClientFromConfig creates an XLayer signing client from CLI configuration
func NewXLayerSignerClientFromConfig(logger log.Logger, config XLayerCLIConfig) (*XLayerSignerClient, error) {
	if !config.Enabled {
		return nil, fmt.Errorf("XLayer signer is not enabled")
	}

	xlayerConfig, err := config.ToXLayerConfig()
	if err != nil {
		return nil, fmt.Errorf("invalid XLayer config: %w", err)
	}

	return NewXLayerSignerClient(logger, xlayerConfig)
}
