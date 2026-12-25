// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {Script, console} from "forge-std/Script.sol";
import {MatchEscrow} from "../src/MatchEscrow.sol";

/// @notice Deploys MatchEscrow with settings from the environment. Broadcasts only when forge is run with `--broadcast`.
contract Deploy is Script {
    function run() external returns (MatchEscrow escrow) {
        address usdc = vm.envAddress("USDC_ADDRESS");
        address owner = vm.envAddress("OWNER_ADDRESS");
        address signer = vm.envAddress("RESULT_SIGNER_ADDRESS");
        address feeRecipient = vm.envAddress("FEE_RECIPIENT_ADDRESS");

        console.log("Chain ID:     ", block.chainid);
        console.log("USDC:         ", usdc);
        console.log("Owner:        ", owner);
        console.log("Result signer:", signer);
        console.log("Fee recipient:", feeRecipient);

        vm.startBroadcast(vm.envUint("DEPLOYER_PRIVATE_KEY"));
        escrow = new MatchEscrow(usdc, owner, signer, feeRecipient);
        vm.stopBroadcast();

        console.log("MatchEscrow:  ", address(escrow));
    }
}
