// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {Deploy} from "../script/Deploy.s.sol";
import {PotEscrow} from "../src/PotEscrow.sol";
import {PotEscrowBase} from "./PotEscrowBase.sol";

contract DeployTest is PotEscrowBase {
    function test_DeployScriptUsesTheEnvironment() public {
        (address deployer, uint256 deployerKey) = makeAddrAndKey("deployer");
        vm.setEnv("USDC_ADDRESS", vm.toString(address(usdc)));
        vm.setEnv("OWNER_ADDRESS", vm.toString(owner));
        vm.setEnv("SIGNER_ADDRESS", vm.toString(signer));
        vm.setEnv("COLLECTOR_ADDRESS", vm.toString(collector));
        vm.setEnv("DEPLOYER_PRIVATE_KEY", vm.toString(bytes32(deployerKey)));

        PotEscrow deployed = new Deploy().run();

        assertEq(address(deployed.usdc()), address(usdc));
        assertEq(deployed.owner(), owner);
        assertEq(deployed.signer(), signer);
        assertEq(deployed.collector(), collector);
        assertEq(deployed.FEE_BPS(), 200);
        assertEq(deployed.minDeposit(), 1e6);
        assertEq(deployed.maxDeposit(), 100e6);
        assertEq(deployed.timeout(), 1 hours);
        assertTrue(deployed.owner() != deployer);
    }
}
