// SPDX-License-Identifier: MIT
pragma solidity 0.8.28;

import { Test } from "forge-std/Test.sol";
import { TransparentUpgradeableProxy } from
    "@openzeppelin/contracts-v5/proxy/transparent/TransparentUpgradeableProxy.sol";
import { Initializable } from "@openzeppelin/contracts-upgradeable-v5/proxy/utils/Initializable.sol";
import { OwnableUpgradeable } from "@openzeppelin/contracts-upgradeable-v5/access/OwnableUpgradeable.sol";
import { XLayerSystemConfig } from "src/L1/XLayerSystemConfig.sol";
import { IXLayerConfig } from "src/L2/IXLayerConfig.sol";

/// @dev Records the last deposit and mirrors OptimismPortal2's minimum gas limit formula.
contract XLayerConfigPortalMock {
    address public lastFrom;
    address public lastTo;
    uint256 public lastValue;
    uint64 public lastGasLimit;
    bool public lastIsCreation;
    bytes public lastData;
    uint256 public depositCount;

    function depositTransaction(
        address _to,
        uint256 _value,
        uint64 _gasLimit,
        bool _isCreation,
        bytes memory _data
    )
        external
        payable
    {
        lastFrom = msg.sender;
        lastTo = _to;
        lastValue = _value;
        lastGasLimit = _gasLimit;
        lastIsCreation = _isCreation;
        lastData = _data;
        depositCount++;
    }

    function minimumGasLimit(uint64 _byteCount) external pure returns (uint64) {
        return _byteCount * 40 + 21000;
    }
}

contract XLayerSystemConfigWordsHarness is XLayerSystemConfig {
    function setFeatureValues(uint256 _id, bytes32[] memory _values) external {
        featureFlags |= 1 << _id;
        configValuesById[_id] = _values;
    }

    function configWords() external view returns (uint256) {
        return _configWords();
    }
}

contract XLayerSystemConfigTest is Test {
    event FeatureConfigSet(uint256 indexed id, bool enabled, uint256 l2EffectiveBlock, bytes32[] configValues);
    event XLayerConfigPrecompileSet(address indexed previous, address indexed current);

    address internal constant L2_XLAYER_CONFIG = 0x786C617965720000000000000000000000000000;
    uint256 internal constant ML_DSA = 3;
    uint256 internal constant SLH_DSA = 4;
    uint256 internal constant EOA_SIGN_POLICY = 5;
    uint256 internal constant ECRECOVER_POLICY = 7;

    XLayerSystemConfig internal implementation;
    XLayerSystemConfig internal config;
    XLayerConfigPortalMock internal portal;

    address internal owner = makeAddr("owner");
    address internal proxyAdminOwner = makeAddr("proxyAdminOwner");
    address internal nonOwner = makeAddr("nonOwner");
    bytes32 internal policy = bytes32(uint256(uint160(makeAddr("eoaPolicy"))));

    function setUp() public {
        portal = new XLayerConfigPortalMock();
        implementation = new XLayerSystemConfig();
        config = XLayerSystemConfig(
            address(
                new TransparentUpgradeableProxy(address(implementation), proxyAdminOwner, bytes(""))
            )
        );
        vm.prank(proxyAdminOwner);
        config.initialize(owner, address(portal), L2_XLAYER_CONFIG);
    }

    function _values(bytes32 _value) internal pure returns (bytes32[] memory values) {
        values = new bytes32[](1);
        values[0] = _value;
    }

    function _set(uint256 _id, bool _enabled, uint256 _block, bytes32[] memory _configValues) internal {
        vm.prank(owner);
        config.setFeatureConfig(_id, _enabled, _block, _configValues);
    }

    function _assertDepositMatchesLatestConfig() internal view {
        (uint256 flags, IXLayerConfig.FeatureConfig[] memory configs, uint256 effectiveBlock) =
            config.getLatestConfig();
        bytes memory expected = abi.encodeCall(IXLayerConfig.setConfig, (flags, configs, effectiveBlock));
        assertEq(portal.lastFrom(), address(config));
        assertEq(portal.lastTo(), config.xlayerConfigPrecompile());
        assertEq(portal.lastValue(), 0);
        assertFalse(portal.lastIsCreation());
        assertEq(portal.lastData(), expected);
        assertGe(portal.lastGasLimit(), config.MIN_L2_GAS_LIMIT());
        assertGe(portal.lastGasLimit(), portal.minimumGasLimit(uint64(expected.length)));
    }

    function test_initialize_setsOwnerAndPortal_succeeds() external view {
        assertEq(config.owner(), owner);
        assertEq(address(config.portal()), address(portal));
        assertEq(config.L2_XLAYER_CONFIG(), 0x786C617965720000000000000000000000000000);
        assertEq(config.xlayerConfigPrecompile(), config.L2_XLAYER_CONFIG());
        assertEq(config.MAX_CONFIG_WORDS(), 2048);
        assertEq(config.MIN_L2_GAS_LIMIT(), 2_000_000);
        (uint256 flags, IXLayerConfig.FeatureConfig[] memory configs, uint256 effectiveBlock) =
            config.getLatestConfig();
        assertEq(flags, 0);
        assertEq(configs.length, 0);
        assertEq(effectiveBlock, 0);
    }

    function test_initialize_twice_reverts() external {
        vm.expectRevert(Initializable.InvalidInitialization.selector);
        config.initialize(owner, address(portal), L2_XLAYER_CONFIG);
    }

    function test_initialize_implementation_reverts() external {
        vm.expectRevert(Initializable.InvalidInitialization.selector);
        implementation.initialize(owner, address(portal), L2_XLAYER_CONFIG);
    }

    function test_initialize_zeroAddress_reverts() external {
        XLayerSystemConfig fresh = new XLayerSystemConfig();
        for (uint256 i; i < 3; i++) {
            address initialOwner = i == 0 ? address(0) : owner;
            address initialPortal = i == 1 ? address(0) : address(portal);
            address initialTarget = i == 2 ? address(0) : L2_XLAYER_CONFIG;
            XLayerSystemConfig freshProxy = XLayerSystemConfig(
                address(
                    new TransparentUpgradeableProxy(address(fresh), proxyAdminOwner, bytes(""))
                )
            );
            vm.prank(proxyAdminOwner);
            vm.expectRevert(XLayerSystemConfig.ZeroAddress.selector);
            freshProxy.initialize(initialOwner, initialPortal, initialTarget);
        }
    }

    function test_initialize_notProxyAdminOwner_reverts() external {
        XLayerSystemConfig freshImplementation = new XLayerSystemConfig();
        XLayerSystemConfig freshProxy = XLayerSystemConfig(
            address(
                new TransparentUpgradeableProxy(
                    address(freshImplementation), proxyAdminOwner, bytes("")
                )
            )
        );
        vm.prank(nonOwner);
        vm.expectRevert(
            abi.encodeWithSelector(XLayerSystemConfig.UnauthorizedInitializer.selector, nonOwner)
        );
        freshProxy.initialize(owner, address(portal), L2_XLAYER_CONFIG);
    }

    function test_initialize_setsXLayerConfigPrecompile_succeeds() external {
        address initialTarget = makeAddr("initialTarget");
        XLayerSystemConfig freshImplementation = new XLayerSystemConfig();
        XLayerSystemConfig freshProxy = XLayerSystemConfig(
            address(
                new TransparentUpgradeableProxy(address(freshImplementation), proxyAdminOwner, bytes(""))
            )
        );
        vm.prank(proxyAdminOwner);
        freshProxy.initialize(owner, address(portal), initialTarget);
        assertEq(freshProxy.xlayerConfigPrecompile(), initialTarget);
    }

    function test_setXLayerConfigPrecompile_succeeds() external {
        address mock = makeAddr("mock");

        vm.expectEmit(address(config));
        emit XLayerConfigPrecompileSet(L2_XLAYER_CONFIG, mock);
        vm.prank(owner);
        config.setXLayerConfigPrecompile(mock);
        assertEq(config.xlayerConfigPrecompile(), mock);

        _set(ML_DSA, true, 120, new bytes32[](0));
        assertEq(portal.lastTo(), mock);
        _assertDepositMatchesLatestConfig();
    }

    function test_setXLayerConfigPrecompile_notOwner_reverts() external {
        vm.prank(nonOwner);
        vm.expectRevert(abi.encodeWithSelector(OwnableUpgradeable.OwnableUnauthorizedAccount.selector, nonOwner));
        config.setXLayerConfigPrecompile(makeAddr("mock"));
    }

    function test_setXLayerConfigPrecompile_zeroAddress_reverts() external {
        vm.prank(owner);
        vm.expectRevert(XLayerSystemConfig.ZeroAddress.selector);
        config.setXLayerConfigPrecompile(address(0));
    }

    function test_setFeatureConfig_notOwner_reverts() external {
        vm.prank(nonOwner);
        vm.expectRevert(abi.encodeWithSelector(OwnableUpgradeable.OwnableUnauthorizedAccount.selector, nonOwner));
        config.setFeatureConfig(ML_DSA, true, 120, new bytes32[](0));
    }

    function test_setFeatureConfig_featureIdOutOfRange_reverts() external {
        vm.prank(owner);
        vm.expectRevert(abi.encodeWithSelector(XLayerSystemConfig.FeatureIdOutOfRange.selector, 256));
        config.setFeatureConfig(256, true, 120, new bytes32[](0));
    }

    function test_setFeatureConfig_zeroEffectiveBlock_reverts() external {
        vm.prank(owner);
        vm.expectRevert(abi.encodeWithSelector(XLayerSystemConfig.InvalidEffectiveBlock.selector, 0));
        config.setFeatureConfig(ML_DSA, true, 0, new bytes32[](0));
    }

    function test_setFeatureConfig_replacesPendingEffectiveBlock_succeeds() external {
        _set(ML_DSA, true, 120, new bytes32[](0));
        _set(SLH_DSA, true, 110, new bytes32[](0));

        assertEq(config.l2EffectiveBlock(), 110);
        (uint256 flags, IXLayerConfig.FeatureConfig[] memory configs, uint256 effectiveBlock) =
            config.getLatestConfig();
        assertEq(flags, (1 << ML_DSA) | (1 << SLH_DSA));
        assertEq(configs.length, 0);
        assertEq(effectiveBlock, 110);
        assertEq(portal.depositCount(), 2);
        _assertDepositMatchesLatestConfig();
    }

    function test_setFeatureConfig_tooManyConfigValues_reverts() external {
        vm.prank(owner);
        vm.expectRevert(abi.encodeWithSelector(XLayerSystemConfig.TooManyConfigValues.selector, 33));
        config.setFeatureConfig(EOA_SIGN_POLICY, true, 120, new bytes32[](33));
    }

    function test_setFeatureConfig_maxFeatureValues_succeeds() external {
        _set(EOA_SIGN_POLICY, true, 120, new bytes32[](32));
        (bool enabled, bytes32[] memory values) = config.getFeatureConfig(EOA_SIGN_POLICY);
        assertTrue(enabled);
        assertEq(values.length, 32);
        _assertDepositMatchesLatestConfig();
    }

    function test_configWords_supports255FeatureAddresses() external {
        XLayerSystemConfigWordsHarness harness = new XLayerSystemConfigWordsHarness();
        for (uint256 id = 1; id < config.MAX_FEATURES(); id++) {
            harness.setFeatureValues(id, _values(bytes32(id)));
        }
        assertEq(harness.configWords(), 1_277);
    }

    function test_configWords_limitBoundary() external {
        XLayerSystemConfigWordsHarness harness = new XLayerSystemConfigWordsHarness();
        for (uint256 id; id < 255; id++) {
            uint256 count = id < 24 ? 32 : (id == 24 ? 28 : 1);
            harness.setFeatureValues(id, new bytes32[](count));
        }
        assertEq(harness.configWords(), 2_048);

        harness.setFeatureValues(24, new bytes32[](29));
        assertEq(harness.configWords(), 2_049);
    }

    function test_setFeatureConfig_highestFeatureValues_succeeds() external {
        _set(255, true, 120, new bytes32[](32));
        (uint256 flags, IXLayerConfig.FeatureConfig[] memory configs,) =
            config.getLatestConfig();
        assertEq(flags, 1 << 255);
        assertEq(configs.length, 1);
        assertEq(configs[0].configValues.length, 32);
        _assertDepositMatchesLatestConfig();
    }

    function test_setFeatureConfig_valuesForDisabledFeature_reverts() external {
        vm.prank(owner);
        vm.expectRevert(XLayerSystemConfig.ConfigValuesForDisabledFeature.selector);
        config.setFeatureConfig(EOA_SIGN_POLICY, false, 120, _values(policy));
    }

    function test_setFeatureConfig_enableWithoutValues_succeeds() external {
        vm.expectEmit(address(config));
        emit FeatureConfigSet(ML_DSA, true, 120, new bytes32[](0));
        _set(ML_DSA, true, 120, new bytes32[](0));

        (bool enabled, bytes32[] memory values) = config.getFeatureConfig(ML_DSA);
        assertTrue(enabled);
        assertEq(values.length, 0);

        (uint256 flags, IXLayerConfig.FeatureConfig[] memory configs, uint256 effectiveBlock) =
            config.getLatestConfig();
        assertEq(flags, 1 << ML_DSA);
        assertEq(configs.length, 0);
        assertEq(effectiveBlock, 120);
        _assertDepositMatchesLatestConfig();
    }

    function test_setFeatureConfig_aggregatesEnabledValuesInIdOrder_succeeds() external {
        _set(0, true, 110, new bytes32[](0));
        _set(ECRECOVER_POLICY, true, 111, _values(policy));
        _set(ML_DSA, true, 112, new bytes32[](0));
        _set(EOA_SIGN_POLICY, true, 120, _values(policy));

        (uint256 flags, IXLayerConfig.FeatureConfig[] memory configs, uint256 effectiveBlock) =
            config.getLatestConfig();
        assertEq(flags, (1 << 0) | (1 << ML_DSA) | (1 << EOA_SIGN_POLICY) | (1 << ECRECOVER_POLICY));
        assertEq(effectiveBlock, 120);
        assertEq(configs.length, 2);
        assertEq(configs[0].id, EOA_SIGN_POLICY);
        assertEq(configs[0].configValues, _values(policy));
        assertEq(configs[1].id, ECRECOVER_POLICY);
        assertEq(configs[1].configValues, _values(policy));
        assertEq(portal.depositCount(), 4);
        _assertDepositMatchesLatestConfig();
    }

    function test_setFeatureConfig_disableClearsBitAndValues_succeeds() external {
        _set(EOA_SIGN_POLICY, true, 120, _values(policy));
        _set(EOA_SIGN_POLICY, false, 130, new bytes32[](0));

        (bool enabled, bytes32[] memory values) = config.getFeatureConfig(EOA_SIGN_POLICY);
        assertFalse(enabled);
        assertEq(values.length, 0);

        (uint256 flags, IXLayerConfig.FeatureConfig[] memory configs, uint256 effectiveBlock) =
            config.getLatestConfig();
        assertEq(flags, 0);
        assertEq(configs.length, 0);
        assertEq(effectiveBlock, 130);
        _assertDepositMatchesLatestConfig();

        // Re-enabling starts from the new values only.
        bytes32 nextPolicy = bytes32(uint256(0xbeef));
        _set(EOA_SIGN_POLICY, true, 140, _values(nextPolicy));
        (, values) = config.getFeatureConfig(EOA_SIGN_POLICY);
        assertEq(values, _values(nextPolicy));
    }

    function test_setFeatureConfig_highestBit_succeeds() external {
        _set(255, true, 120, _values(policy));
        (uint256 flags, IXLayerConfig.FeatureConfig[] memory configs,) = config.getLatestConfig();
        assertEq(flags, 1 << 255);
        assertEq(configs.length, 1);
        assertEq(configs[0].id, 255);
        _assertDepositMatchesLatestConfig();
    }

    function test_getFeatureConfig_outOfRange_returnsDisabled() external view {
        (bool enabled, bytes32[] memory values) = config.getFeatureConfig(256);
        assertFalse(enabled);
        assertEq(values.length, 0);
    }

    function testFuzz_setFeatureConfig_depositMatchesLatestConfig_succeeds(
        uint8 _id,
        bool _enabled,
        uint256 _block
    )
        external
    {
        _block = bound(_block, 1, type(uint256).max);
        _set(_id, _enabled, _block, _enabled ? _values(policy) : new bytes32[](0));
        (bool enabled,) = config.getFeatureConfig(_id);
        assertEq(enabled, _enabled);
        _assertDepositMatchesLatestConfig();
    }
}
