// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {Deploy} from "../script/Deploy.s.sol";
import {MatchEscrow} from "../src/MatchEscrow.sol";
import {MatchEscrowBase} from "./MatchEscrowBase.sol";

contract DeployTest is MatchEscrowBase {
    function test_DeployScriptUsesTheEnvironment() public {
        (address deployer, uint256 deployerKey) = makeAddrAndKey("deployer");
        vm.setEnv("USDC_ADDRESS", vm.toString(address(usdc)));
        vm.setEnv("OWNER_ADDRESS", vm.toString(owner));
        vm.setEnv("RESULT_SIGNER_ADDRESS", vm.toString(signer));
        vm.setEnv("FEE_RECIPIENT_ADDRESS", vm.toString(feeRecipient));
        vm.setEnv("DEPLOYER_PRIVATE_KEY", vm.toString(bytes32(deployerKey)));

        MatchEscrow deployed = new Deploy().run();

        assertEq(address(deployed.usdc()), address(usdc));
        assertEq(deployed.owner(), owner);
        assertEq(deployed.resultSigner(), signer);
        assertEq(deployed.feeRecipient(), feeRecipient);
        assertEq(deployed.FEE_BPS(), 200);
        assertEq(deployed.minStake(), 1e6);
        assertEq(deployed.maxStake(), 100e6);
        assertEq(deployed.timeout(), 1 hours);
        assertTrue(deployed.owner() != deployer);
    }
}
