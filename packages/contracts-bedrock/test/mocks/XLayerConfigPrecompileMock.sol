// SPDX-License-Identifier: MIT
pragma solidity 0.8.28;

import { IXLayerConfig } from "src/L2/IXLayerConfig.sol";

/// @notice Test-only L2 target used to validate XLayerSystemConfig force txs.
/// @dev It intentionally does not enforce caller authorization or block-effective semantics.
contract XLayerConfigPrecompileMock is IXLayerConfig {
    uint256 public latestFeatureFlags;
    uint256 public latestEffectiveBlock;
    uint256 public setConfigCount;
    address public lastCaller;

    FeatureConfig[] private _latestFeatureConfigs;

    event ConfigSet(address indexed caller, uint256 featureFlags, uint256 l2EffectiveBlock, uint256 configCount);

    function setConfig(
        uint256 featureFlags,
        FeatureConfig[] calldata featureConfigs,
        uint256 l2EffectiveBlock
    )
        external
        override
    {
        lastCaller = msg.sender;
        latestFeatureFlags = featureFlags;
        latestEffectiveBlock = l2EffectiveBlock;
        setConfigCount++;

        delete _latestFeatureConfigs;
        for (uint256 i; i < featureConfigs.length; i++) {
            _latestFeatureConfigs.push();
            FeatureConfig storage targetConfig = _latestFeatureConfigs[i];
            targetConfig.id = featureConfigs[i].id;
            for (uint256 j; j < featureConfigs[i].configValues.length; j++) {
                targetConfig.configValues.push(featureConfigs[i].configValues[j]);
            }
        }

        emit ConfigSet(msg.sender, featureFlags, l2EffectiveBlock, featureConfigs.length);
    }

    function getConfig()
        external
        view
        override
        returns (uint256 featureFlags, FeatureConfig[] memory featureConfigs, uint256 effectiveBlock)
    {
        return (latestFeatureFlags, _latestFeatureConfigs, latestEffectiveBlock);
    }

    function getPendingConfig()
        external
        pure
        override
        returns (uint256 featureFlags, FeatureConfig[] memory featureConfigs, uint256 effectiveBlock)
    {
        return (0, new FeatureConfig[](0), 0);
    }

    function getFeatureEnabled(uint256 bit)
        external
        view
        override
        returns (bool enabled, bytes32[] memory configValues)
    {
        uint256 flags = latestFeatureFlags;
        if (bit >= 256 || flags & 1 == 0 || flags & (uint256(1) << bit) == 0) {
            return (false, new bytes32[](0));
        }
        for (uint256 i; i < _latestFeatureConfigs.length; i++) {
            if (_latestFeatureConfigs[i].id == bit) {
                return (true, _latestFeatureConfigs[i].configValues);
            }
        }
        return (true, new bytes32[](0));
    }

    function authorizedCaller() external view override returns (address) {
        return lastCaller;
    }
}
