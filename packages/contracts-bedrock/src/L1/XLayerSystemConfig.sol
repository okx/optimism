// SPDX-License-Identifier: MIT
pragma solidity 0.8.28;

import { Initializable } from "@openzeppelin/contracts-upgradeable-v5/proxy/utils/Initializable.sol";
import { OwnableUpgradeable } from "@openzeppelin/contracts-upgradeable-v5/access/OwnableUpgradeable.sol";
import { IOptimismPortal2 } from "interfaces/L1/IOptimismPortal2.sol";

/// @title XLayerSystemConfig
/// @notice L1 owner-controlled source of XLayer execution config force deposits.
/// @dev Config deposits execute in their containing L2 block. The execution client snapshots
///      config before processing that block, so the new settings take effect in the next block.
contract XLayerSystemConfig is Initializable, OwnableUpgradeable {
    uint256 public constant MAX_WORDS = 8;
    uint256 public constant FLAG_BITS = 255;
    uint256 public constant CONTINUATION_BIT = uint256(1) << 255;
    uint256 public constant FEATURE_CONFIG_ENABLED = 1 << 0;
    uint256 public constant FEATURE_GASLESS = 1 << 1;
    uint256 public constant FEATURE_FORCE_TX_BLACKLIST = 1 << 2;
    uint64 public constant CONFIG_DEPOSIT_GAS = 1_000_000;
    address public constant XLAYER_CONFIG_STATE = 0x786c617965720000000000000000000000000102;
    address public constant MAINNET_TESTNET_GASLESS = 0x19787404b0c70021b4752028f7e3a92313885B27;
    address public constant BLACKLIST = 0x59055c0ef0be92018b33f877a3eB816355791727;
    address public constant DEVNET_GASLESS = 0xA9092BC02e2000a3F8996D1991621E9A03Ef2dfE;
    address public constant DEVNET_BLACKLIST = 0xb1AC000000000000000000000000000000000001;

    IOptimismPortal2 public portal;
    uint256 public configVersion;
    uint256[] private _featureWords;
    uint256[] private _precompileWords;
    address[3] private _featureAddresses;

    event ConfigForceDeposited(uint256 indexed configVersion, bytes32 indexed calldataHash);
    error InvalidAddress();
    error InvalidWordCount();
    error InvalidContinuation(uint256 index);

    /// @notice Seeds baseline config and immediately queues its L2 activation deposit.
    function initialize(address initialOwner, IOptimismPortal2 optimismPortal, uint256 l2ChainId)
        external
        initializer
    {
        if (initialOwner == address(0) || address(optimismPortal) == address(0)) revert InvalidAddress();
        __Ownable_init(initialOwner);
        portal = optimismPortal;

        bool devnet = l2ChainId == 195;
        _featureWords.push(FEATURE_CONFIG_ENABLED | FEATURE_GASLESS | FEATURE_FORCE_TX_BLACKLIST);
        _precompileWords.push(0);
        _featureAddresses[0] = devnet ? DEVNET_GASLESS : MAINNET_TESTNET_GASLESS;
        _featureAddresses[1] = devnet ? DEVNET_BLACKLIST : BLACKLIST;
        configVersion = 1;
        _sendConfig();
    }

    function featureWords() external view returns (uint256[] memory) {
        return _featureWords;
    }

    function precompileWords() external view returns (uint256[] memory) {
        return _precompileWords;
    }

    function featureAddresses() external view returns (address[3] memory) {
        return _featureAddresses;
    }

    function setFeatureEnabled(uint256 flagId, bool isEnabled) external onlyOwner {
        _setFlag(_featureWords, flagId, isEnabled);
        ++configVersion;
        _sendConfig();
    }

    function setPrecompileEnabled(uint256 flagId, bool isEnabled) external onlyOwner {
        _setFlag(_precompileWords, flagId, isEnabled);
        ++configVersion;
        _sendConfig();
    }

    function setFeatureAddress(uint256 slotId, address value) external onlyOwner {
        if (slotId >= 3) revert InvalidAddress();
        _featureAddresses[slotId] = value;
        ++configVersion;
        _sendConfig();
    }

    /// @notice Re-sends the current configuration without changing its contents.
    function resyncConfig() external onlyOwner {
        ++configVersion;
        _sendConfig();
    }

    /// @notice Replaces the L2 configuration and queues it as a force deposit.
    function setConfig(
        uint256[] calldata featureWords_,
        uint256[] calldata precompileWords_,
        address[3] calldata featureAddresses_
    ) external onlyOwner {
        _validateWords(featureWords_);
        _validateWords(precompileWords_);
        delete _featureWords;
        delete _precompileWords;
        for (uint256 i; i < featureWords_.length; ++i) _featureWords.push(featureWords_[i]);
        for (uint256 i; i < precompileWords_.length; ++i) _precompileWords.push(precompileWords_[i]);
        _featureAddresses = featureAddresses_;
        ++configVersion;
        _sendConfig();
    }

    function _sendConfig() internal {
        bytes memory callData = abi.encodeCall(
            IXLayerConfigState.applyConfig,
            (configVersion, _featureWords, _precompileWords, _featureAddresses)
        );
        portal.depositTransaction(XLAYER_CONFIG_STATE, 0, CONFIG_DEPOSIT_GAS, false, callData);
        emit ConfigForceDeposited(configVersion, keccak256(callData));
    }

    function _validateWords(uint256[] calldata words) private pure {
        if (words.length == 0 || words.length > MAX_WORDS) revert InvalidWordCount();
        for (uint256 i; i < words.length; ++i) {
            bool hasNext = words[i] & CONTINUATION_BIT != 0;
            if (hasNext != (i + 1 < words.length)) revert InvalidContinuation(i);
        }
    }

    function _setFlag(uint256[] storage words, uint256 flagId, bool isEnabled) private {
        if (flagId >= MAX_WORDS * FLAG_BITS) revert InvalidWordCount();
        uint256 wordIndex = flagId / FLAG_BITS;
        uint256 bitIndex = flagId % FLAG_BITS;
        while (words.length <= wordIndex) words.push(0);

        uint256 mask = uint256(1) << bitIndex;
        if (isEnabled) {
            words[wordIndex] |= mask;
        } else {
            words[wordIndex] &= ~mask;
        }
        _normalizeContinuation(words);
    }

    function _normalizeContinuation(uint256[] storage words) private {
        for (uint256 i; i < words.length; ++i) {
            if (i + 1 < words.length) {
                words[i] |= CONTINUATION_BIT;
            } else {
                words[i] &= ~CONTINUATION_BIT;
            }
        }
    }
}

interface IXLayerConfigState {
    function applyConfig(
        uint256 newVersion,
        uint256[] calldata featureWords,
        uint256[] calldata precompileWords,
        address[3] calldata featureAddresses
    ) external;
}
