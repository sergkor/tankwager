// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {ReentrancyGuard} from "@openzeppelin/contracts/utils/ReentrancyGuard.sol";
import {MockUSDC} from "./mocks/MockUSDC.sol";
import {PotEscrow} from "../src/PotEscrow.sol";
import {PotEscrowBase} from "./PotEscrowBase.sol";

/// @notice Results, refunds, balances and claims.
contract PotEscrowPayoutTest is PotEscrowBase {
    // -------------------------------------------------------------- Results

    function test_StrongerHostWins() public {
        _start(ID);
        bytes memory result = _result(ID, alice);
        vm.expectEmit(address(escrow));
        emit PotEscrow.MatchSettled(ID, alice, 1_950_599, 39_808);
        vm.expectEmit(address(escrow));
        emit PotEscrow.BalanceCredited(ID, alice, 11_950_599);
        vm.prank(mallory); // Anyone can submit it.
        escrow.settle(ID, alice, result);

        _assertStatus(ID, PotEscrow.Status.Settled);
        assertEq(usdc.balanceOf(collector), 39_808);
        _claim(alice);
        _claim(bob);
        assertEq(usdc.balanceOf(alice), START_BALANCE + 1_950_599);
        assertEq(usdc.balanceOf(bob), START_BALANCE - BOB_RISK);
        assertEq(usdc.balanceOf(address(escrow)), 0);
        assertEq(escrow.totalBalance(), 0);
    }

    function test_WeakerOpponentWins() public {
        _start(ID);
        escrow.settle(ID, bob, _result(ID, bob));

        assertEq(usdc.balanceOf(collector), 200_000);
        assertEq(escrow.balances(alice), 0);
        _claim(bob);
        assertEq(usdc.balanceOf(bob), START_BALANCE + 9_800_000);
        assertEq(usdc.balanceOf(alice), START_BALANCE - DEPOSIT);
        assertEq(usdc.balanceOf(address(escrow)), 0);
    }

    function test_DrawReturnsBothRisksWithoutFee() public {
        _start(ID);
        bytes memory result = _result(ID, address(0));
        vm.expectEmit(address(escrow));
        emit PotEscrow.MatchSettled(ID, address(0), 0, 0);
        escrow.settle(ID, address(0), result);

        assertEq(usdc.balanceOf(collector), 0);
        _claim(alice);
        _claim(bob);
        assertEq(usdc.balanceOf(alice), START_BALANCE);
        assertEq(usdc.balanceOf(bob), START_BALANCE);
    }

    function test_RevertWhen_WinnerIsNotAPlayer() public {
        _start(ID);
        bytes memory result = _result(ID, mallory);
        vm.expectRevert(abi.encodeWithSelector(PotEscrow.InvalidWinner.selector, ID, mallory));
        escrow.settle(ID, mallory, result);
    }

    function test_RevertWhen_ResultSignatureIsInvalid() public {
        _start(ID);
        (, uint256 otherKey) = makeAddrAndKey("other signer");
        bytes32 digest = escrow.hashResult(ID, bob);
        _expectSettleRevert(bob, _signDigest(otherKey, digest));
        _expectSettleRevert(bob, "");
        _expectSettleRevert(bob, new bytes(65));
        _expectSettleRevert(bob, _result(ID, alice)); // another winner
        _expectSettleRevert(bob, _result(keccak256("other"), bob)); // another match

        // The other valid form of the same signature is refused too.
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(signerKey, digest);
        uint256 order = 0xFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFEBAAEDCE6AF48A03BBFD25E8CD0364141;
        _expectSettleRevert(bob, abi.encodePacked(r, bytes32(order - uint256(s)), v == 27 ? uint8(28) : uint8(27)));
    }

    function test_RevertWhen_ATicketIsUsedAsAResult() public {
        _start(ID);
        _expectSettleRevert(bob, _ticket(ID, bob, OPPONENT_SEAT, BOB_ELO));
    }

    function test_RevertWhen_ResultIsReplayedOnAnotherChain() public {
        _start(ID);
        bytes memory result = _result(ID, bob);
        vm.chainId(8453);
        _expectSettleRevert(bob, result);
    }

    function test_RevertWhen_SettlingInWrongStatus() public {
        bytes memory result = _result(ID, alice);
        vm.expectRevert(_wrongStatus(ID, PotEscrow.Status.None, PotEscrow.Status.Active));
        escrow.settle(ID, alice, result);
        _create(ID, DEPOSIT);
        vm.expectRevert(_wrongStatus(ID, PotEscrow.Status.Open, PotEscrow.Status.Active));
        escrow.settle(ID, alice, result);
        _join(ID, DEPOSIT);
        escrow.settle(ID, alice, result);
        vm.expectRevert(_wrongStatus(ID, PotEscrow.Status.Settled, PotEscrow.Status.Active));
        escrow.settle(ID, alice, result);
    }

    function test_ReplacingTheSignerInvalidatesOldResults() public {
        _start(ID);
        bytes memory oldResult = _result(ID, bob);
        (address newSigner, uint256 newKey) = makeAddrAndKey("new signer");
        vm.prank(owner);
        escrow.setSigner(newSigner);
        _expectSettleRevert(bob, oldResult);
        signerKey = newKey;
        escrow.settle(ID, bob, _result(ID, bob));
    }

    // -------------------------------------------------------------- Refunds

    function test_EitherPlayerCanTakeTheRefund() public {
        address[2] memory callers = [alice, bob];
        for (uint256 i = 0; i < callers.length; i++) {
            bytes32 id = keccak256(abi.encode("refund", i));
            _start(id);
            skip(1 hours);
            vm.expectEmit(address(escrow));
            emit PotEscrow.MatchExpired(id, callers[i]);
            vm.prank(callers[i]);
            escrow.refundExpired(id);
            _assertStatus(id, PotEscrow.Status.Cancelled);
        }
        _claim(alice);
        _claim(bob);
        assertEq(usdc.balanceOf(alice), START_BALANCE);
        assertEq(usdc.balanceOf(bob), START_BALANCE);
        assertEq(usdc.balanceOf(collector), 0);
    }

    function test_LateResultCountsUntilTheRefund() public {
        _start(ID);
        skip(2 hours);
        escrow.settle(ID, bob, _result(ID, bob));
        vm.expectRevert(_wrongStatus(ID, PotEscrow.Status.Settled, PotEscrow.Status.Active));
        vm.prank(alice);
        escrow.refundExpired(ID);

        bytes32 refunded = keccak256("refunded");
        _start(refunded);
        skip(1 hours);
        vm.prank(alice);
        escrow.refundExpired(refunded);
        bytes memory result = _result(refunded, bob);
        vm.expectRevert(_wrongStatus(refunded, PotEscrow.Status.Cancelled, PotEscrow.Status.Active));
        escrow.settle(refunded, bob, result);
    }

    function test_RevertWhen_RefundIsNotAllowed() public {
        _create(ID, DEPOSIT);
        vm.expectRevert(_wrongStatus(ID, PotEscrow.Status.Open, PotEscrow.Status.Active));
        vm.prank(alice);
        escrow.refundExpired(ID);

        _join(ID, DEPOSIT);
        uint256 deadline = vm.getBlockTimestamp() + 1 hours;
        vm.warp(deadline - 1);
        vm.expectRevert(abi.encodeWithSelector(PotEscrow.NotExpired.selector, ID, deadline));
        vm.prank(alice);
        escrow.refundExpired(ID);
        vm.warp(deadline);
        vm.expectRevert(abi.encodeWithSelector(PotEscrow.NotPlayer.selector, ID, mallory));
        vm.prank(mallory);
        escrow.refundExpired(ID);
    }

    function test_TimeoutChangeDoesNotAffectJoinedMatches() public {
        _start(ID);
        vm.prank(owner);
        escrow.setTimeout(15 minutes);
        uint256 deadline = vm.getBlockTimestamp() + 1 hours;
        skip(30 minutes);
        vm.expectRevert(abi.encodeWithSelector(PotEscrow.NotExpired.selector, ID, deadline));
        vm.prank(alice);
        escrow.refundExpired(ID);
    }

    // ------------------------------------------------------ Balances, claims

    function test_UnriskedPartCanBeClaimedDuringTheMatch() public {
        _start(ID);
        vm.expectEmit(address(escrow));
        emit PotEscrow.Claimed(bob, DEPOSIT - BOB_RISK);
        vm.prank(bob);
        escrow.claim();
        assertEq(usdc.balanceOf(bob), START_BALANCE - BOB_RISK);
        assertEq(usdc.balanceOf(address(escrow)), ALICE_RISK + BOB_RISK);

        escrow.settle(ID, bob, _result(ID, bob));
        assertEq(escrow.balances(bob), BOB_RISK + 9_800_000);
    }

    function test_OneClaimCollectsSeveralMatches() public {
        bytes32 other = keccak256("match 2");
        _start(ID);
        _start(other);
        escrow.settle(ID, bob, _result(ID, bob));
        escrow.settle(other, address(0), _result(other, address(0)));
        assertEq(escrow.balances(bob), DEPOSIT + 9_800_000 + DEPOSIT);
        _claim(bob);
        assertEq(usdc.balanceOf(bob), START_BALANCE + 9_800_000);
    }

    function test_RevertWhen_NothingToClaim() public {
        vm.expectRevert(abi.encodeWithSelector(PotEscrow.NothingToClaim.selector, mallory));
        vm.prank(mallory);
        escrow.claim();

        _start(ID);
        _claim(bob);
        vm.expectRevert(abi.encodeWithSelector(PotEscrow.NothingToClaim.selector, bob));
        vm.prank(bob);
        escrow.claim();
    }

    function test_BlockedPlayerDoesNotLockTheOther() public {
        _start(ID);
        usdc.setBlocked(alice, true);
        escrow.settle(ID, alice, _result(ID, alice));
        _claim(bob);

        vm.expectRevert(abi.encodeWithSelector(MockUSDC.Blocked.selector, alice));
        vm.prank(alice);
        escrow.claim();
        assertEq(escrow.balances(alice), 11_950_599, "the balance is kept");
        usdc.setBlocked(alice, false);
        _claim(alice);
        assertEq(usdc.balanceOf(alice), START_BALANCE + 1_950_599);
    }

    function test_BlockedCollectorCollectsTheFeeLater() public {
        _start(ID);
        usdc.setBlocked(collector, true);
        escrow.settle(ID, bob, _result(ID, bob));
        assertEq(escrow.balances(collector), 200_000);
        usdc.setBlocked(collector, false);
        _claim(collector);
        assertEq(usdc.balanceOf(collector), 200_000);
    }

    function test_BlockedHostCanStillCancel() public {
        _create(ID, DEPOSIT);
        usdc.setBlocked(alice, true);
        vm.prank(alice);
        escrow.cancelMatch(ID);
        _assertStatus(ID, PotEscrow.Status.Cancelled);
        usdc.setBlocked(alice, false);
        _claim(alice);
        assertEq(usdc.balanceOf(alice), START_BALANCE);
    }

    function test_LowGasCannotKeepTheFeeFromBeingPaid() public {
        _start(ID);
        bytes memory call = abi.encodeCall(PotEscrow.settle, (ID, bob, _result(ID, bob)));
        uint256 snapshot = vm.snapshotState();
        for (uint256 gasLimit = 30_000; gasLimit <= 250_000; gasLimit += 500) {
            (bool ok,) = address(escrow).call{gas: gasLimit}(call);
            if (ok) assertEq(usdc.balanceOf(collector), 200_000, "the fee was not paid out");
            vm.revertToState(snapshot);
        }
        (bool success,) = address(escrow).call{gas: 250_000}(call);
        assertTrue(success, "the highest limit should be enough");
    }

    function test_PlayersCanGetOutWhilePaused() public {
        bytes32 open = keccak256("open");
        bytes32 expiring = keccak256("expiring");
        _start(ID);
        _start(expiring);
        _create(open, DEPOSIT);
        vm.prank(owner);
        escrow.pause();

        escrow.settle(ID, bob, _result(ID, bob));
        vm.prank(alice);
        escrow.cancelMatch(open);
        skip(1 hours);
        vm.prank(alice);
        escrow.refundExpired(expiring);
        _claim(alice);
        _claim(bob);
        assertEq(usdc.balanceOf(address(escrow)), 0);
    }

    function test_ReentrancyIsBlocked() public {
        _start(ID);
        bytes32 other = keccak256("match 2");
        _start(other);
        usdc.setHook(address(escrow), abi.encodeCall(PotEscrow.settle, (other, bob, _result(other, bob))));
        _claim(bob);

        assertFalse(usdc.hookSucceeded());
        assertEq(bytes4(usdc.hookResult()), ReentrancyGuard.ReentrancyGuardReentrantCall.selector);
        _assertStatus(other, PotEscrow.Status.Active);
    }

    // ----------------------------------------------------------------- Fuzz

    function testFuzz_NothingIsLostOrCreated(
        uint256 depositA,
        uint16 eloA,
        uint256 depositB,
        uint16 eloB,
        uint8 outcome
    ) public {
        depositA = bound(depositA, 1e6, 100e6);
        depositB = bound(depositB, 1e6, 100e6);
        address winner = [alice, bob, address(0)][outcome % 3];
        bytes memory ticket = _ticket(ID, alice, HOST_SEAT, eloA);
        vm.prank(alice);
        escrow.createMatch(ID, depositA, eloA, _expiry(), ticket);
        ticket = _ticket(ID, bob, OPPONENT_SEAT, eloB);
        vm.prank(bob);
        escrow.joinMatch(ID, depositB, eloB, _expiry(), ticket);
        PotEscrow.Match memory m = escrow.getMatch(ID);
        escrow.settle(ID, winner, _result(ID, winner));

        uint256 fee = usdc.balanceOf(collector);
        uint256 balanceA = escrow.balances(alice);
        uint256 balanceB = escrow.balances(bob);
        assertEq(balanceA + balanceB + fee, depositA + depositB);
        assertEq(usdc.balanceOf(address(escrow)), balanceA + balanceB);
        if (winner == alice) {
            assertGe(balanceA, depositA, "a winner lost money");
            assertEq(balanceB, depositB - m.opponentRisk);
            assertEq(fee, uint256(m.opponentRisk) * 2 / 100);
        } else if (winner == bob) {
            assertGe(balanceB, depositB, "a winner lost money");
            assertEq(balanceA, depositA - m.hostRisk);
            assertEq(fee, uint256(m.hostRisk) * 2 / 100);
        } else {
            assertEq(balanceA, depositA);
            assertEq(balanceB, depositB);
        }
    }

    function testFuzz_OutsiderNeverWins(address winner) public {
        vm.assume(winner != alice && winner != bob && winner != address(0));
        _start(ID);
        bytes memory result = _result(ID, winner);
        vm.expectRevert(abi.encodeWithSelector(PotEscrow.InvalidWinner.selector, ID, winner));
        escrow.settle(ID, winner, result);
    }

    // -------------------------------------------------------------- Helpers

    function _claim(address account) private {
        if (escrow.balances(account) == 0) return;
        vm.prank(account);
        escrow.claim();
    }

    function _expectSettleRevert(address winner, bytes memory signature) private {
        vm.expectRevert(PotEscrow.InvalidSignature.selector);
        escrow.settle(ID, winner, signature);
    }
}
