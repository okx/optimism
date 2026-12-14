// SPDX-License-Identifier: MIT
pragma solidity 0.8.28;

/// @title IXLayerConfig
/// @notice ABI for the stateful XLayerConfig L2 precompile at
///         0x786C617965720000000000000000000000000000. The precompile stores an old and a new
///         config record and selects, for every L2 block, the record with the largest
///         effectiveBlock not after that block. An empty state disables every feature.
interface IXLayerConfig {
    /// @notice Opaque per-feature values. `id` is the feature bit in `featureFlags`.
    struct FeatureConfig {
        uint256 id;
        bytes32[] configValues;
    }

    /// @notice Submits a complete config effective from `l2EffectiveBlock`. Only callable by the
    ///         L1-to-L2 alias of the chain's XLayerSystemConfig, i.e. through a force tx.
    function setConfig(
        uint256 featureFlags,
        FeatureConfig[] calldata featureConfigs,
        uint256 l2EffectiveBlock
    )
        external;

    /// @notice Returns the config effective in the current block, or zero values when none is.
    function getConfig()
        external
        view
        returns (uint256 featureFlags, FeatureConfig[] memory featureConfigs, uint256 effectiveBlock);

    /// @notice Returns the submitted config that is not effective yet, or zero values.
    function getPendingConfig()
        external
        view
        returns (uint256 featureFlags, FeatureConfig[] memory featureConfigs, uint256 effectiveBlock);

    /// @notice Returns whether a feature is effective in the current block and its values.
    ///         Bit 0 is the global switch: when it is clear, every feature is disabled.
    function getFeatureEnabled(uint256 bit) external view returns (bool enabled, bytes32[] memory configValues);

    /// @notice Returns the only caller allowed to call setConfig, or zero when none is configured.
    function authorizedCaller() external view returns (address);
}
