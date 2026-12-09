// SPDX-License-Identifier: MIT
pragma solidity 0.8.28;

import { AddressAliasHelper } from "src/vendor/AddressAliasHelper.sol";

/// @title XLayerConfigState
/// @notice L2 storage for XLayer execution feature and precompile flags.
/// @dev This contract has no initializer. Zero storage is a valid legacy configuration. The
///      predeploy address and the authorized L1 SystemConfig alias are supplied by genesis.
contract XLayerConfigState {
    uint256 public constant MAX_WORDS = 8;
    uint256 public constant CONTINUATION_BIT = uint256(1) << 255;
    bytes32 public constant CONFIG_VERSION_SLOT = keccak256("xlayer.config.state.version");
    bytes32 public constant FEATURE_WORDS_SLOT = keccak256("xlayer.config.state.feature.words");
    bytes32 public constant PRECOMPILE_WORDS_SLOT = keccak256("xlayer.config.state.precompile.words");
    bytes32 public constant FEATURE_ADDRESSES_SLOT = keccak256("xlayer.config.state.feature.addresses");
    bytes32 public constant AUTHORIZED_L1_SLOT = keccak256("xlayer.config.state.authorized.l1");

    uint256 public constant FEATURE_CONFIG_ENABLED = 1 << 0;
    uint256 public constant FEATURE_GASLESS = 1 << 1;
    uint256 public constant FEATURE_FORCE_TX_BLACKLIST = 1 << 2;
    uint256 public constant FEATURE_EOA_SIGN_POLICY = 1 << 3;
    uint256 public constant FEATURE_EIP7702_AUTHORITY_GUARD = 1 << 4;
    uint256 public constant PRECOMPILE_ECRECOVER_POLICY = 1 << 0;
    uint256 public constant PRECOMPILE_ML_DSA = 1 << 1;
    uint256 public constant PRECOMPILE_SLH_DSA = 1 << 2;
    uint256 public constant FEATURE_ADDRESS_COUNT = 3;

    error UnauthorizedL1SystemConfig();
    error NonIncreasingConfigVersion(uint256 currentVersion, uint256 newVersion);
    error InvalidWordCount();
    error InvalidContinuation(uint256 index);

    event ConfigUpdated(uint256 indexed configVersion);

    modifier onlyL1SystemConfig() {
        address l1SystemConfig;
        bytes32 slot = AUTHORIZED_L1_SLOT;
        assembly ("memory-safe") {
            l1SystemConfig := sload(slot)
        }
        if (msg.sender != AddressAliasHelper.applyL1ToL2Alias(l1SystemConfig)) {
            revert UnauthorizedL1SystemConfig();
        }
        _;
    }

    function configVersion() external view returns (uint256 value) {
        bytes32 slot = CONFIG_VERSION_SLOT;
        assembly ("memory-safe") {
            value := sload(slot)
        }
    }

    function authorizedL1SystemConfig() external view returns (address value) {
        bytes32 slot = AUTHORIZED_L1_SLOT;
        assembly ("memory-safe") {
            value := sload(slot)
        }
    }

    function featureWord(uint256 index) external view returns (uint256 value) {
        require(index < MAX_WORDS, "word index too large");
        bytes32 slot = bytes32(uint256(FEATURE_WORDS_SLOT) + index);
        assembly ("memory-safe") {
            value := sload(slot)
        }
    }

    function precompileWord(uint256 index) external view returns (uint256 value) {
        require(index < MAX_WORDS, "word index too large");
        bytes32 slot = bytes32(uint256(PRECOMPILE_WORDS_SLOT) + index);
        assembly ("memory-safe") {
            value := sload(slot)
        }
    }

    function featureAddress(uint256 index) external view returns (address value) {
        require(index < FEATURE_ADDRESS_COUNT, "address index too large");
        bytes32 slot = bytes32(uint256(FEATURE_ADDRESSES_SLOT) + index);
        assembly ("memory-safe") {
            value := sload(slot)
        }
    }

    /// @notice Applies a complete configuration delivered by the aliased L1 SystemConfig.
    /// @dev An all-zero word array is accepted and represents the legacy state. Bit 255 is
    ///      metadata; the remaining bits are flags. Every non-final word must set it and the
    ///      final word must clear it, preventing truncation or ambiguous encodings.
    function applyConfig(
        uint256 newVersion,
        uint256[] calldata featureWords,
        uint256[] calldata precompileWords,
        address[3] calldata featureAddresses
    ) external onlyL1SystemConfig {
        uint256 current;
        bytes32 versionSlot = CONFIG_VERSION_SLOT;
        assembly ("memory-safe") {
            current := sload(versionSlot)
        }
        if (newVersion <= current) revert NonIncreasingConfigVersion(current, newVersion);
        _validateWords(featureWords);
        _validateWords(precompileWords);

        for (uint256 i; i < MAX_WORDS; ++i) {
            bytes32 featureSlot = bytes32(uint256(FEATURE_WORDS_SLOT) + i);
            bytes32 precompileSlot = bytes32(uint256(PRECOMPILE_WORDS_SLOT) + i);
            uint256 featureValue = i < featureWords.length ? featureWords[i] : 0;
            uint256 precompileValue = i < precompileWords.length ? precompileWords[i] : 0;
            assembly ("memory-safe") {
                sstore(featureSlot, featureValue)
                sstore(precompileSlot, precompileValue)
            }
        }
        for (uint256 i; i < FEATURE_ADDRESS_COUNT; ++i) {
            bytes32 addressSlot = bytes32(uint256(FEATURE_ADDRESSES_SLOT) + i);
            address feature = featureAddresses[i];
            assembly ("memory-safe") {
                sstore(addressSlot, feature)
            }
        }
        assembly ("memory-safe") {
            sstore(versionSlot, newVersion)
        }
        emit ConfigUpdated(newVersion);
    }

    function _validateWords(uint256[] calldata words) private pure {
        if (words.length == 0 || words.length > MAX_WORDS) revert InvalidWordCount();
        for (uint256 i; i < words.length; ++i) {
            bool hasNext = words[i] & CONTINUATION_BIT != 0;
            if (hasNext != (i + 1 < words.length)) revert InvalidContinuation(i);
        }
    }
}
