// SPDX-License-Identifier: MIT
pragma solidity 0.8.28;

/// @title IXLayerConfig
/// @notice ABI for the stateful XLayerConfig L2 precompile.
interface IXLayerConfig {
    struct FeatureAddress {
        uint256 bitIndex;
        bytes32[] values;
    }

    function owner() external view returns (address);
    function transferOwnership(address newOwner) external;
    function setConfig(uint256[] calldata featureWords, FeatureAddress[] calldata featureAddresses)
        external;
    function getConfig()
        external
        view
        returns (uint256[] memory featureWords, FeatureAddress[] memory featureAddresses);
    function getFeatureEnabled(uint256 featureBit)
        external
        view
        returns (bool enabled, bytes32[] memory values);
}
