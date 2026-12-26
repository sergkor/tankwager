// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {Script, console} from "forge-std/Script.sol";
import {PotEscrow} from "../src/PotEscrow.sol";

/// @notice Deploys PotEscrow with settings from the environment. Broadcasts only when forge is run with `--broadcast`.
contract Deploy is Script {
    function run() external returns (PotEscrow escrow) {
        address usdc = vm.envAddress("USDC_ADDRESS");
        address owner = vm.envAddress("OWNER_ADDRESS");
        address signer = vm.envAddress("SIGNER_ADDRESS");
        address collector = vm.envAddress("COLLECTOR_ADDRESS");

        console.log("Chain ID:     ", block.chainid);
        console.log("USDC:         ", usdc);
        console.log("Owner:        ", owner);
        console.log("Signer:       ", signer);
        console.log("Collector:    ", collector);

        vm.startBroadcast(vm.envUint("DEPLOYER_PRIVATE_KEY"));
        escrow = new PotEscrow(usdc, owner, signer, collector);
        vm.stopBroadcast();

        console.log("PotEscrow:    ", address(escrow));
    }
}
