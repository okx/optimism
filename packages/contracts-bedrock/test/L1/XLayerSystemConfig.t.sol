// SPDX-License-Identifier: MIT
pragma solidity 0.8.28;

import { Test } from "forge-std/Test.sol";
import { XLayerSystemConfig } from "src/L1/XLayerSystemConfig.sol";
import { IOptimismPortal2 } from "interfaces/L1/IOptimismPortal2.sol";

contract MockOptimismPortal {
    address public lastTo;
    uint256 public lastValue;
    uint64 public lastGasLimit;
    bool public lastIsCreation;
    bytes public lastData;
    uint256 public depositCount;

    function depositTransaction(address to, uint256 value, uint64 gasLimit, bool isCreation, bytes calldata data)
        external
        payable
    {
        lastTo = to;
        lastValue = value;
        lastGasLimit = gasLimit;
        lastIsCreation = isCreation;
        lastData = data;
        ++depositCount;
    }
}

contract XLayerSystemConfigTest is Test {
    XLayerSystemConfig internal config;
    MockOptimismPortal internal portal;

    address internal constant OWNER = address(0xA11CE);

    function setUp() public {
        portal = new MockOptimismPortal();
        config = new XLayerSystemConfig();
        config.initialize(OWNER, IOptimismPortal2(payable(address(portal))), 195);
    }

    function test_initializeSeedsDevnetBaselineAndDeposit() external view {
        uint256[] memory featureWords = config.featureWords();
        uint256[] memory precompileWords = config.precompileWords();
        address[3] memory addresses = config.featureAddresses();

        assertEq(featureWords.length, 1);
        assertEq(
            featureWords[0],
            config.FEATURE_CONFIG_ENABLED() | config.FEATURE_GASLESS() | config.FEATURE_FORCE_TX_BLACKLIST()
        );
        assertEq(precompileWords.length, 1);
        assertEq(precompileWords[0], 0);
        assertEq(addresses[0], config.DEVNET_GASLESS());
        assertEq(addresses[1], config.DEVNET_BLACKLIST());
        assertEq(addresses[2], address(0));
        assertEq(config.configVersion(), 1);
        assertEq(portal.depositCount(), 1);
        assertEq(portal.lastTo(), config.XLAYER_CONFIG_STATE());
        assertEq(portal.lastValue(), 0);
        assertEq(portal.lastIsCreation(), false);
    }

    function test_initializeSeedsMainnetBaseline() external {
        XLayerSystemConfig mainnetConfig = new XLayerSystemConfig();
        mainnetConfig.initialize(OWNER, IOptimismPortal2(payable(address(portal))), 196);
        address[3] memory addresses = mainnetConfig.featureAddresses();

        assertEq(addresses[0], mainnetConfig.MAINNET_TESTNET_GASLESS());
        assertEq(addresses[1], mainnetConfig.BLACKLIST());
        assertEq(addresses[2], address(0));
    }

    function test_setFeatureFlagExtendsWordsAndDeposits() external {
        vm.prank(OWNER);
        config.setFeatureEnabled(255, true);

        uint256[] memory words = config.featureWords();
        assertEq(words.length, 2);
        assertEq(words[0] & config.CONTINUATION_BIT(), config.CONTINUATION_BIT());
        assertEq(words[1] & 1, 1);
        assertEq(config.configVersion(), 2);
        assertEq(portal.depositCount(), 2);
    }

    function test_setPrecompileFlagUpdatesWordsAndDeposits() external {
        vm.prank(OWNER);
        config.setPrecompileEnabled(1, true);

        uint256[] memory words = config.precompileWords();
        assertEq(words.length, 1);
        assertEq(words[0] & 2, 2);
        assertEq(config.configVersion(), 2);
        assertEq(portal.depositCount(), 2);
    }

    function test_setFeatureAddressUpdatesAddressAndDeposits() external {
        address policy = address(0xE0A);
        vm.prank(OWNER);
        config.setFeatureAddress(2, policy);

        address[3] memory addresses = config.featureAddresses();
        assertEq(addresses[2], policy);
        assertEq(config.configVersion(), 2);
        assertEq(portal.depositCount(), 2);
    }

    function test_setFeatureEnabledRejectsOutOfRangeFlag() external {
        vm.prank(OWNER);
        vm.expectRevert(XLayerSystemConfig.InvalidWordCount.selector);
        config.setFeatureEnabled(config.MAX_WORDS() * config.FLAG_BITS(), true);
    }

    function test_setConfigRequiresValidContinuation() external {
        uint256[] memory features = new uint256[](2);
        features[0] = 1;
        features[1] = 0;
        uint256[] memory precompiles = new uint256[](1);
        address[3] memory addresses;

        vm.prank(OWNER);
        vm.expectRevert();
        config.setConfig(features, precompiles, addresses);
    }

    function test_nonOwnerCannotChangeConfig() external {
        uint256[] memory features = new uint256[](1);
        uint256[] memory precompiles = new uint256[](1);
        address[3] memory addresses;

        vm.expectRevert();
        config.setConfig(features, precompiles, addresses);
    }
}
