package sysgo

import "github.com/ethereum/go-ethereum/common"

// XLayerConfig is the fixed L2 address of the stateful XLayerConfig precompile.
var XLayerConfig = common.HexToAddress("0x786c617965720000000000000000000000000000")

// XLayerConfigArtifact is the Forge artifact containing the precompile ABI.
const XLayerConfigArtifact = "IXLayerConfig.sol/IXLayerConfig.json"
