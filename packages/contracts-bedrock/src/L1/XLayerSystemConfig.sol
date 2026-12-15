// SPDX-License-Identifier: MIT
pragma solidity 0.8.28;

import { Initializable } from "@openzeppelin/contracts-upgradeable-v5/proxy/utils/Initializable.sol";
import { OwnableUpgradeable } from "@openzeppelin/contracts-upgradeable-v5/access/OwnableUpgradeable.sol";
import { IXLayerConfig } from "src/L2/IXLayerConfig.sol";

/// @notice The OptimismPortal2 functions used to send the config force tx.
interface IXLayerConfigPortal {
    function depositTransaction(
        address _to,
        uint256 _value,
        uint64 _gasLimit,
        bool _isCreation,
        bytes memory _data
    )
        external
        payable;

    function minimumGasLimit(uint64 _byteCount) external pure returns (uint64);
}

interface IOZProxyAdmin {
    function owner() external view returns (address);
}

/// @custom:proxied true
/// @title XLayerSystemConfig
/// @notice L1 source of truth for X Layer feature flags. The owner updates one feature at a time;
///         every update aggregates the complete config and sends it to the L2 XLayerConfig
///         precompile as a force tx through OptimismPortal2. Because this contract is the sender,
///         the deposit arrives from its L1-to-L2 alias, the only caller the precompile trusts.
/// @dev L2 validates `l2EffectiveBlock` against the current L2 block. A deposit that L2 rejects
///      leaves this contract ahead of L2 until the owner submits a later effective block.
contract XLayerSystemConfig is Initializable, OwnableUpgradeable {
    bytes32 private constant PROXY_ADMIN_SLOT =
        0xb53127684a568b3173ae13b9f8a6016e243e63b6e8ee1178d6a717850b5d6103;

    /// @notice Canonical L2 address of the XLayerConfig precompile.
    address public constant L2_XLAYER_CONFIG = 0x786C617965720000000000000000000000000000;

    /// @notice Number of feature bits in `featureFlags`; valid feature IDs are below this value.
    uint256 public constant MAX_FEATURES = 256;

    /// @notice Maximum number of values one feature may carry, matching the L2 precompile.
    uint256 public constant MAX_CONFIG_VALUES = 32;

    /// @notice Maximum ABI-encoded words in one complete `FeatureConfig[]` value.
    /// @dev 2,048 words hold all 255 non-global feature IDs with one `bytes32` each
    ///      (1,277 words) and leave room for additional values.
    uint256 public constant MAX_CONFIG_WORDS = 2048;

    /// @notice Lower bound of the L2 gas limit of the config force tx.
    /// @dev Covers the maximum 2,048-word calldata and 500,000 precompile gas.
    uint64 public constant MIN_L2_GAS_LIMIT = 2_000_000;

    /// @notice Portal used to send the config force tx.
    IXLayerConfigPortal public portal;

    /// @notice Aggregated feature flags of the latest submitted config.
    uint256 public featureFlags;

    /// @notice L2 effective block of the latest submitted config, or 0 before the first update.
    uint256 public l2EffectiveBlock;

    /// @notice Values of each enabled feature.
    mapping(uint256 => bytes32[]) internal configValuesById;

    /// @notice Current L2 target of config force txs.
    address public xlayerConfigPrecompile;

    /// @notice Emitted when the owner updates one feature.
    event FeatureConfigSet(uint256 indexed id, bool enabled, uint256 l2EffectiveBlock, bytes32[] configValues);

    /// @notice Emitted when the aggregated config is sent to L2.
    event ConfigDeposited(uint256 featureFlags, uint256 l2EffectiveBlock, bytes data);

    /// @notice Emitted when the L2 config target is changed.
    event XLayerConfigPrecompileSet(address indexed previous, address indexed current);

    /// @notice Thrown when an address argument is zero.
    error ZeroAddress();

    /// @notice Thrown when the proxy admin cannot be found.
    error ProxyAdminNotFound();

    /// @notice Thrown when the initializer is called by an address other than the proxy admin.
    error UnauthorizedInitializer(address caller);

    /// @notice Thrown when a feature ID does not fit in `featureFlags`.
    error FeatureIdOutOfRange(uint256 id);

    /// @notice Thrown when `l2EffectiveBlock` is zero.
    error InvalidEffectiveBlock(uint256 l2EffectiveBlock);

    /// @notice Thrown when a feature carries more than `MAX_CONFIG_VALUES` values.
    error TooManyConfigValues(uint256 count);

    /// @notice Thrown when the complete feature config exceeds `MAX_CONFIG_WORDS`.
    error TooManyConfigWords(uint256 count);

    /// @notice Thrown when values are supplied for a feature that is being disabled.
    error ConfigValuesForDisabledFeature();

    /// @custom:oz-upgrades-unsafe-allow constructor
    constructor() {
        _disableInitializers();
    }

    /// @notice Initializes the owner and the portal used for force txs.
    /// @param _owner  Owner allowed to update features.
    /// @param _portal OptimismPortal2 of the X Layer chain.
    /// @param _xlayerConfigPrecompile Initial L2 target for config force txs.
    function initialize(address _owner, address _portal, address _xlayerConfigPrecompile) external initializer {
        _assertOnlyProxyAdminOrProxyAdminOwner();
        if (
            _owner == address(0) || _portal == address(0) || _xlayerConfigPrecompile == address(0)
        ) revert ZeroAddress();
        __Ownable_init(_owner);
        portal = IXLayerConfigPortal(_portal);
        xlayerConfigPrecompile = _xlayerConfigPrecompile;
        emit XLayerConfigPrecompileSet(address(0), _xlayerConfigPrecompile);
    }

    /// @notice Sets the L2 target for subsequent config force txs.
    function setXLayerConfigPrecompile(address _xlayerConfigPrecompile) external onlyOwner {
        if (_xlayerConfigPrecompile == address(0)) revert ZeroAddress();
        address previous = xlayerConfigPrecompile;
        xlayerConfigPrecompile = _xlayerConfigPrecompile;
        emit XLayerConfigPrecompileSet(previous, _xlayerConfigPrecompile);
    }

    /// @notice Enables or disables one feature and sends the complete config to L2.
    /// @param _id               Feature bit, below `MAX_FEATURES`.
    /// @param _enabled          Whether the feature is enabled.
    /// @param _l2EffectiveBlock First L2 block using the new config; L2 requires it to be in the future.
    /// @param _configValues     Opaque values of the feature; must be empty when disabling.
    function setFeatureConfig(
        uint256 _id,
        bool _enabled,
        uint256 _l2EffectiveBlock,
        bytes32[] calldata _configValues
    )
        external
        onlyOwner
    {
        if (_id >= MAX_FEATURES) revert FeatureIdOutOfRange(_id);
        if (_l2EffectiveBlock == 0) revert InvalidEffectiveBlock(_l2EffectiveBlock);
        if (_configValues.length > MAX_CONFIG_VALUES) revert TooManyConfigValues(_configValues.length);

        uint256 bit = 1 << _id;
        if (_enabled) {
            featureFlags |= bit;
            configValuesById[_id] = _configValues;
        } else {
            if (_configValues.length != 0) revert ConfigValuesForDisabledFeature();
            featureFlags &= ~bit;
            delete configValuesById[_id];
        }
        l2EffectiveBlock = _l2EffectiveBlock;
        uint256 configWords = _configWords();
        if (configWords > MAX_CONFIG_WORDS) revert TooManyConfigWords(configWords);
        emit FeatureConfigSet(_id, _enabled, _l2EffectiveBlock, _configValues);

        (uint256 flags, IXLayerConfig.FeatureConfig[] memory configs, uint256 effectiveBlock) = getLatestConfig();
        bytes memory data = abi.encodeCall(IXLayerConfig.setConfig, (flags, configs, effectiveBlock));
        uint64 gasLimit = portal.minimumGasLimit(uint64(data.length));
        if (gasLimit < MIN_L2_GAS_LIMIT) gasLimit = MIN_L2_GAS_LIMIT;
        portal.depositTransaction(xlayerConfigPrecompile, 0, gasLimit, false, data);
        emit ConfigDeposited(flags, effectiveBlock, data);
    }

    /// @notice Reverts unless the caller is the OZ proxy admin or its owner.
    function _assertOnlyProxyAdminOrProxyAdminOwner() internal view {
        address proxyAdmin;
        bytes32 slot = PROXY_ADMIN_SLOT;
        assembly ("memory-safe") {
            proxyAdmin := sload(slot)
        }
        if (proxyAdmin == address(0)) revert ProxyAdminNotFound();
        if (msg.sender != proxyAdmin && IOZProxyAdmin(proxyAdmin).owner() != msg.sender) {
            revert UnauthorizedInitializer(msg.sender);
        }
    }

    /// @notice Returns whether a feature is enabled and its values; disabled features return
    ///         false and no values.
    /// @param _id Feature bit.
    function getFeatureConfig(uint256 _id) external view returns (bool enabled, bytes32[] memory configValues) {
        if (_id >= MAX_FEATURES || featureFlags & (1 << _id) == 0) return (false, new bytes32[](0));
        return (true, configValuesById[_id]);
    }

    /// @notice Returns the arguments of the latest `setConfig` force tx: all feature flags, the
    ///         values of every enabled feature that has values in ascending ID order, and the L2
    ///         effective block.
    function getLatestConfig()
        public
        view
        returns (uint256 flags, IXLayerConfig.FeatureConfig[] memory configs, uint256 effectiveBlock)
    {
        flags = featureFlags;
        effectiveBlock = l2EffectiveBlock;

        uint256 count;
        for (uint256 id; id < MAX_FEATURES; id++) {
            if (_hasValues(flags, id)) count++;
        }
        configs = new IXLayerConfig.FeatureConfig[](count);
        uint256 index;
        for (uint256 id; id < MAX_FEATURES && index < count; id++) {
            if (_hasValues(flags, id)) {
                configs[index++] = IXLayerConfig.FeatureConfig({ id: id, configValues: configValuesById[id] });
            }
        }
    }

    /// @notice Returns the ABI-encoded word count of the current enabled feature configs.
    function _configWords() internal view returns (uint256 words) {
        uint256 count;
        uint256 valueCount;
        for (uint256 id; id < MAX_FEATURES; id++) {
            if (_hasValues(featureFlags, id)) {
                count++;
                valueCount += configValuesById[id].length;
            }
        }
        if (count == 0) return 0;
        words = 2 + count * 4 + valueCount;
    }

    /// @notice Returns whether feature `_id` is enabled in `_flags` and has stored values.
    function _hasValues(uint256 _flags, uint256 _id) internal view returns (bool) {
        return _flags & (1 << _id) != 0 && configValuesById[_id].length != 0;
    }
}
