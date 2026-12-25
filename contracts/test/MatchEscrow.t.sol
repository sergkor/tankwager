// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {Ownable} from "@openzeppelin/contracts/access/Ownable.sol";
import {IERC20Errors} from "@openzeppelin/contracts/interfaces/draft-IERC6093.sol";
import {Pausable} from "@openzeppelin/contracts/utils/Pausable.sol";
import {ReentrancyGuard} from "@openzeppelin/contracts/utils/ReentrancyGuard.sol";
import {MatchEscrow} from "../src/MatchEscrow.sol";
import {MatchEscrowBase} from "./MatchEscrowBase.sol";
import {MockUSDC} from "./mocks/MockUSDC.sol";

contract MatchEscrowTest is MatchEscrowBase {
    // ------------------------------------------------------------ Lifecycle

    function test_WinnerGets1960AndFeeWalletGets040() public {
        vm.expectEmit(address(escrow));
        emit MatchEscrow.MatchCreated(ID, alice, STAKE);
        _create(ID, STAKE);
        _assertStatus(ID, MatchEscrow.Status.Open);
        assertEq(usdc.balanceOf(address(escrow)), STAKE);

        vm.expectEmit(address(escrow));
        emit MatchEscrow.MatchJoined(ID, bob, STAKE, block.timestamp + 1 hours);
        vm.prank(bob);
        escrow.joinMatch(ID);

        MatchEscrow.Match memory m = escrow.getMatch(ID);
        assertEq(m.player1, alice);
        assertEq(m.player2, bob);
        assertEq(m.stake, STAKE);
        assertEq(m.activatedAt, block.timestamp);
        assertEq(m.refundableAt, block.timestamp + 1 hours);
        _assertStatus(ID, MatchEscrow.Status.Active);

        bytes memory signature = _sign(ID, bob);
        vm.expectEmit(address(escrow));
        emit MatchEscrow.MatchSettled(ID, bob, 19_600_000, 400_000);
        vm.prank(mallory); // Anyone can submit a signed result.
        escrow.settle(ID, bob, signature);

        assertEq(usdc.balanceOf(bob), START_BALANCE - STAKE + 19_600_000);
        assertEq(usdc.balanceOf(alice), START_BALANCE - STAKE);
        assertEq(usdc.balanceOf(feeRecipient), 400_000);
        assertEq(usdc.balanceOf(address(escrow)), 0);
        _assertStatus(ID, MatchEscrow.Status.Settled);
    }

    function test_Player1CanWin() public {
        _start(ID, STAKE);
        escrow.settle(ID, alice, _sign(ID, alice));
        assertEq(usdc.balanceOf(alice), START_BALANCE - STAKE + 19_600_000);
    }

    function test_DrawRefundsBothWithoutFee() public {
        _start(ID, STAKE);
        bytes memory signature = _sign(ID, address(0));
        vm.expectEmit(address(escrow));
        emit MatchEscrow.MatchSettled(ID, address(0), STAKE, 0);
        escrow.settle(ID, address(0), signature);
        _assertEveryoneRefunded();
        _assertStatus(ID, MatchEscrow.Status.Settled);
    }

    function test_CancelRefundsCreator() public {
        _create(ID, STAKE);
        vm.expectEmit(address(escrow));
        emit MatchEscrow.MatchCancelled(ID, alice, STAKE);
        vm.prank(alice);
        escrow.cancelMatch(ID);
        _assertEveryoneRefunded();
        _assertStatus(ID, MatchEscrow.Status.Cancelled);
    }

    function test_EitherPlayerCanTakeExpiryRefund() public {
        address[2] memory callers = [alice, bob];
        for (uint256 i = 0; i < callers.length; i++) {
            bytes32 id = bytes32(i + 1);
            _start(id, STAKE);
            skip(1 hours); // Exactly at the deadline.
            vm.expectEmit(address(escrow));
            emit MatchEscrow.MatchExpired(id, callers[i], STAKE);
            vm.prank(callers[i]);
            escrow.refundExpired(id);
            _assertEveryoneRefunded();
            _assertStatus(id, MatchEscrow.Status.Cancelled);
        }
    }

    function test_LateResultStillSettlesUntilRefunded() public {
        _start(ID, STAKE);
        skip(2 hours);
        escrow.settle(ID, bob, _sign(ID, bob));
        assertEq(usdc.balanceOf(bob), START_BALANCE - STAKE + 19_600_000);
    }

    function test_MatchesDoNotShareFunds() public {
        bytes32 other = keccak256("match 2");
        _start(ID, STAKE);
        _start(other, 50e6);
        escrow.settle(ID, bob, _sign(ID, bob));
        assertEq(usdc.balanceOf(address(escrow)), 100e6);
        _assertStatus(other, MatchEscrow.Status.Active);
    }

    // --------------------------------------------------------------- Create

    function test_RevertWhen_IdAlreadyExists() public {
        _create(ID, STAKE);
        vm.expectRevert(abi.encodeWithSelector(MatchEscrow.MatchAlreadyExists.selector, ID));
        vm.prank(bob);
        escrow.createMatch(ID, STAKE);
    }

    function test_RevertWhen_FinishedIdIsReused() public {
        _create(ID, STAKE);
        vm.startPrank(alice);
        escrow.cancelMatch(ID);
        vm.expectRevert(abi.encodeWithSelector(MatchEscrow.MatchAlreadyExists.selector, ID));
        escrow.createMatch(ID, STAKE);
        vm.stopPrank();

        bytes32 settled = keccak256("settled");
        _start(settled, STAKE);
        escrow.settle(settled, bob, _sign(settled, bob));
        vm.expectRevert(abi.encodeWithSelector(MatchEscrow.MatchAlreadyExists.selector, settled));
        _create(settled, STAKE);
    }

    function test_RevertWhen_StakeIsOutOfBounds() public {
        uint256[3] memory stakes = [uint256(0), 1e6 - 1, 100e6 + 1];
        for (uint256 i = 0; i < stakes.length; i++) {
            vm.expectRevert(abi.encodeWithSelector(MatchEscrow.StakeOutOfBounds.selector, stakes[i], 1e6, 100e6));
            _create(ID, stakes[i]);
        }
        _create(bytes32(uint256(1)), 1e6);
        _create(bytes32(uint256(2)), 100e6);
    }

    function test_RevertWhen_DepositFails() public {
        address poor = makeAddr("poor");
        vm.expectRevert(
            abi.encodeWithSelector(IERC20Errors.ERC20InsufficientAllowance.selector, address(escrow), 0, STAKE)
        );
        vm.prank(poor);
        escrow.createMatch(ID, STAKE);
        _assertStatus(ID, MatchEscrow.Status.None);

        _create(ID, STAKE);
        vm.expectRevert(
            abi.encodeWithSelector(IERC20Errors.ERC20InsufficientAllowance.selector, address(escrow), 0, STAKE)
        );
        vm.prank(poor);
        escrow.joinMatch(ID);
        _assertStatus(ID, MatchEscrow.Status.Open);
    }

    // ----------------------------------------------------------------- Join

    function test_RevertWhen_JoiningOwnMatch() public {
        _create(ID, STAKE);
        vm.expectRevert(abi.encodeWithSelector(MatchEscrow.CannotJoinOwnMatch.selector, ID));
        vm.prank(alice);
        escrow.joinMatch(ID);
    }

    function test_RevertWhen_JoiningInWrongStatus() public {
        _expectWrongStatus(MatchEscrow.Status.None, MatchEscrow.Status.Open);
        vm.prank(bob);
        escrow.joinMatch(ID);

        _start(ID, STAKE);
        _expectWrongStatus(MatchEscrow.Status.Active, MatchEscrow.Status.Open);
        vm.prank(mallory);
        escrow.joinMatch(ID);

        escrow.settle(ID, bob, _sign(ID, bob));
        _expectWrongStatus(MatchEscrow.Status.Settled, MatchEscrow.Status.Open);
        vm.prank(mallory);
        escrow.joinMatch(ID);
    }

    function test_RevertWhen_JoiningCancelledMatch() public {
        _create(ID, STAKE);
        vm.prank(alice);
        escrow.cancelMatch(ID);
        _expectWrongStatus(MatchEscrow.Status.Cancelled, MatchEscrow.Status.Open);
        vm.prank(bob);
        escrow.joinMatch(ID);
    }

    // --------------------------------------------------------------- Cancel

    function test_RevertWhen_CancellerIsNotCreator() public {
        _create(ID, STAKE);
        vm.expectRevert(abi.encodeWithSelector(MatchEscrow.NotPlayer.selector, ID, bob));
        vm.prank(bob);
        escrow.cancelMatch(ID);
    }

    function test_RevertWhen_CancellingInWrongStatus() public {
        vm.startPrank(alice);
        _expectWrongStatus(MatchEscrow.Status.None, MatchEscrow.Status.Open);
        escrow.cancelMatch(ID);
        vm.stopPrank();

        _start(ID, STAKE);
        vm.startPrank(alice);
        _expectWrongStatus(MatchEscrow.Status.Active, MatchEscrow.Status.Open);
        escrow.cancelMatch(ID);
        vm.stopPrank();

        bytes32 cancelled = keccak256("cancelled");
        _create(cancelled, STAKE);
        vm.startPrank(alice);
        escrow.cancelMatch(cancelled);
        vm.expectRevert(
            abi.encodeWithSelector(
                MatchEscrow.InvalidStatus.selector,
                cancelled,
                MatchEscrow.Status.Cancelled,
                MatchEscrow.Status.Open
            )
        );
        escrow.cancelMatch(cancelled);
        vm.stopPrank();
    }

    // --------------------------------------------------------------- Settle

    function test_RevertWhen_WinnerIsNotAPlayer() public {
        _start(ID, STAKE);
        bytes memory signature = _sign(ID, mallory); // Really signed by the signer key.
        vm.expectRevert(abi.encodeWithSelector(MatchEscrow.InvalidWinner.selector, ID, mallory));
        escrow.settle(ID, mallory, signature);
    }

    function test_RevertWhen_SignatureIsFromWrongSigner() public {
        _start(ID, STAKE);
        (, uint256 otherKey) = makeAddrAndKey("other signer");
        bytes memory signature = _sign(otherKey, escrow, ID, bob);
        vm.expectRevert(MatchEscrow.InvalidSignature.selector);
        escrow.settle(ID, bob, signature);
    }

    function test_RevertWhen_SignatureIsMalformed() public {
        _start(ID, STAKE);
        bytes[3] memory signatures = [bytes(""), hex"1234", new bytes(65)];
        for (uint256 i = 0; i < signatures.length; i++) {
            vm.expectRevert(MatchEscrow.InvalidSignature.selector);
            escrow.settle(ID, bob, signatures[i]);
        }
    }

    function test_RevertWhen_SignatureIsMalleated() public {
        _start(ID, STAKE);
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(signerKey, escrow.hashResult(ID, bob));
        uint256 order = 0xFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFEBAAEDCE6AF48A03BBFD25E8CD0364141;
        bytes memory flipped = abi.encodePacked(r, bytes32(order - uint256(s)), v == 27 ? uint8(28) : uint8(27));
        vm.expectRevert(MatchEscrow.InvalidSignature.selector);
        escrow.settle(ID, bob, flipped);
    }

    function test_RevertWhen_SignatureIsForAnotherResult() public {
        bytes32 other = keccak256("match 2");
        _start(ID, STAKE);
        _start(other, STAKE);
        bytes memory signature = _sign(ID, bob);

        vm.expectRevert(MatchEscrow.InvalidSignature.selector);
        escrow.settle(ID, alice, signature);
        vm.expectRevert(MatchEscrow.InvalidSignature.selector);
        escrow.settle(ID, address(0), signature);
        vm.expectRevert(MatchEscrow.InvalidSignature.selector);
        escrow.settle(other, bob, signature);
    }

    function test_RevertWhen_SettlingInWrongStatus() public {
        bytes memory signature = _sign(ID, alice);
        _expectWrongStatus(MatchEscrow.Status.None, MatchEscrow.Status.Active);
        escrow.settle(ID, alice, signature);

        _create(ID, STAKE);
        _expectWrongStatus(MatchEscrow.Status.Open, MatchEscrow.Status.Active);
        escrow.settle(ID, alice, signature);

        vm.prank(alice);
        escrow.cancelMatch(ID);
        _expectWrongStatus(MatchEscrow.Status.Cancelled, MatchEscrow.Status.Active);
        escrow.settle(ID, alice, signature);
    }

    function test_RevertWhen_SettlingTwice() public {
        _start(ID, STAKE);
        _start(keccak256("match 2"), STAKE); // Leaves money that a second payout could take.
        bytes memory signature = _sign(ID, bob);
        bytes memory draw = _sign(ID, address(0));
        escrow.settle(ID, bob, signature);

        _expectWrongStatus(MatchEscrow.Status.Settled, MatchEscrow.Status.Active);
        escrow.settle(ID, bob, signature);
        _expectWrongStatus(MatchEscrow.Status.Settled, MatchEscrow.Status.Active);
        escrow.settle(ID, address(0), draw);
        assertEq(usdc.balanceOf(address(escrow)), 2 * STAKE);
    }

    // --------------------------------------------------------------- Replay

    function test_RevertWhen_SignatureIsReplayedOnAnotherDeployment() public {
        MatchEscrow second = new MatchEscrow(address(usdc), owner, signer, feeRecipient);
        vm.prank(alice);
        usdc.approve(address(second), STAKE);
        vm.prank(bob);
        usdc.approve(address(second), STAKE);
        vm.prank(alice);
        second.createMatch(ID, STAKE);
        vm.prank(bob);
        second.joinMatch(ID);
        _start(ID, STAKE);

        bytes memory signature = _sign(ID, bob);
        vm.expectRevert(MatchEscrow.InvalidSignature.selector);
        second.settle(ID, bob, signature);
        escrow.settle(ID, bob, signature); // Valid where it was meant for.
    }

    function test_RevertWhen_SignatureIsReplayedOnAnotherChain() public {
        vm.chainId(84532);
        _start(ID, STAKE);
        bytes memory signature = _sign(ID, bob);

        vm.chainId(8453);
        vm.expectRevert(MatchEscrow.InvalidSignature.selector);
        escrow.settle(ID, bob, signature);

        vm.chainId(84532);
        escrow.settle(ID, bob, signature);
    }

    // --------------------------------------------------------------- Expiry

    function test_RevertWhen_RefundingBeforeTimeout() public {
        _start(ID, STAKE);
        uint256 deadline = vm.getBlockTimestamp() + 1 hours;
        skip(1 hours - 1);
        vm.expectRevert(abi.encodeWithSelector(MatchEscrow.NotExpired.selector, ID, deadline));
        vm.prank(alice);
        escrow.refundExpired(ID);
    }

    function test_RevertWhen_RefundCallerIsNotAPlayer() public {
        _start(ID, STAKE);
        skip(1 hours);
        vm.expectRevert(abi.encodeWithSelector(MatchEscrow.NotPlayer.selector, ID, mallory));
        vm.prank(mallory);
        escrow.refundExpired(ID);
    }

    function test_RevertWhen_RefundingInWrongStatus() public {
        vm.startPrank(alice);
        _expectWrongStatus(MatchEscrow.Status.None, MatchEscrow.Status.Active);
        escrow.refundExpired(ID);
        vm.stopPrank();

        _create(ID, STAKE);
        skip(1 days);
        vm.startPrank(alice);
        _expectWrongStatus(MatchEscrow.Status.Open, MatchEscrow.Status.Active);
        escrow.refundExpired(ID);
        vm.stopPrank();

        vm.prank(bob);
        escrow.joinMatch(ID);
        escrow.settle(ID, bob, _sign(ID, bob));
        skip(1 days);
        vm.startPrank(alice);
        _expectWrongStatus(MatchEscrow.Status.Settled, MatchEscrow.Status.Active);
        escrow.refundExpired(ID);
        vm.stopPrank();
    }

    function test_RevertWhen_SettlingOrRefundingAfterRefund() public {
        _start(ID, STAKE);
        skip(1 hours);
        vm.prank(alice);
        escrow.refundExpired(ID);

        bytes memory signature = _sign(ID, bob);
        _expectWrongStatus(MatchEscrow.Status.Cancelled, MatchEscrow.Status.Active);
        escrow.settle(ID, bob, signature);
        _expectWrongStatus(MatchEscrow.Status.Cancelled, MatchEscrow.Status.Active);
        vm.prank(bob);
        escrow.refundExpired(ID);
    }

    function test_TimeoutChangeDoesNotAffectActiveMatches() public {
        _start(ID, STAKE);
        uint256 deadline = vm.getBlockTimestamp() + 1 hours;
        vm.prank(owner);
        escrow.setTimeout(15 minutes);

        skip(15 minutes);
        vm.expectRevert(abi.encodeWithSelector(MatchEscrow.NotExpired.selector, ID, deadline));
        vm.prank(alice);
        escrow.refundExpired(ID);

        bytes32 later = keccak256("later");
        _start(later, STAKE);
        assertEq(escrow.getMatch(later).refundableAt, block.timestamp + 15 minutes);
    }

    // ------------------------------------------------------- Blocked payees

    function test_BlockedPlayerDoesNotLockTheOther() public {
        _start(ID, STAKE);
        usdc.setBlocked(alice, true);
        skip(1 hours);

        vm.expectEmit(address(escrow));
        emit MatchEscrow.PaymentOwed(alice, STAKE);
        vm.prank(bob);
        escrow.refundExpired(ID);
        assertEq(usdc.balanceOf(bob), START_BALANCE);
        assertEq(escrow.owed(alice), STAKE);
        assertEq(escrow.totalOwed(), STAKE);
        assertEq(usdc.balanceOf(address(escrow)), STAKE);

        // Still blocked: the amount stays owed.
        vm.expectRevert();
        vm.prank(alice);
        escrow.withdraw();
        assertEq(escrow.owed(alice), STAKE);

        usdc.setBlocked(alice, false);
        vm.expectEmit(address(escrow));
        emit MatchEscrow.OwedWithdrawn(alice, STAKE);
        vm.prank(alice);
        escrow.withdraw();
        _assertEveryoneRefunded();
        assertEq(escrow.totalOwed(), 0);

        vm.expectRevert(abi.encodeWithSelector(MatchEscrow.NothingOwed.selector, alice));
        vm.prank(alice);
        escrow.withdraw();
    }

    function test_BlockedFeeRecipientDoesNotStopThePayout() public {
        _start(ID, STAKE);
        usdc.setBlocked(feeRecipient, true);
        escrow.settle(ID, bob, _sign(ID, bob));
        assertEq(usdc.balanceOf(bob), START_BALANCE - STAKE + 19_600_000);
        assertEq(escrow.owed(feeRecipient), 400_000);
    }

    function test_BlockedWinnerIsOwedThePayout() public {
        _start(ID, STAKE);
        usdc.setBlocked(bob, true);
        escrow.settle(ID, bob, _sign(ID, bob));
        assertEq(escrow.owed(bob), 19_600_000);
        assertEq(usdc.balanceOf(feeRecipient), 400_000);
    }

    /// @dev A caller must not be able to turn a payable transfer into an owed one by supplying too little gas.
    function test_LowGasCannotForceAnOwedPayment() public {
        _start(ID, STAKE);
        bytes memory call = abi.encodeCall(MatchEscrow.settle, (ID, bob, _sign(ID, bob)));
        uint256 snapshot = vm.snapshotState();
        for (uint256 gasLimit = 30_000; gasLimit <= 250_000; gasLimit += 500) {
            (bool ok,) = address(escrow).call{gas: gasLimit}(call);
            if (ok) assertEq(escrow.totalOwed(), 0, "payment was forced into owed");
            vm.revertToState(snapshot);
        }
        (bool success,) = address(escrow).call{gas: 250_000}(call);
        assertTrue(success, "the highest limit should be enough");
    }

    // --------------------------------------------------------------- Paused

    function test_PauseBlocksOnlyCreateAndJoin() public {
        bytes32 open = keccak256("open");
        bytes32 expiring = keccak256("expiring");
        _start(ID, STAKE);
        _start(expiring, STAKE);
        _create(open, STAKE);
        usdc.setBlocked(feeRecipient, true);
        vm.prank(owner);
        escrow.pause();

        vm.expectRevert(Pausable.EnforcedPause.selector);
        _create(keccak256("new"), STAKE);
        vm.expectRevert(Pausable.EnforcedPause.selector);
        vm.prank(bob);
        escrow.joinMatch(open);

        escrow.settle(ID, bob, _sign(ID, bob));
        vm.prank(alice);
        escrow.cancelMatch(open);
        skip(1 hours);
        vm.prank(alice);
        escrow.refundExpired(expiring);
        usdc.setBlocked(feeRecipient, false);
        vm.prank(feeRecipient);
        escrow.withdraw();
        assertEq(usdc.balanceOf(address(escrow)), 0);

        vm.prank(owner);
        escrow.unpause();
        _start(keccak256("new"), STAKE);
    }

    // ----------------------------------------------------------- Reentrancy

    function test_ReentrancyIsBlocked() public {
        bytes32 other = keccak256("match 2");
        _start(ID, STAKE);
        _start(other, STAKE);
        usdc.setHook(address(escrow), abi.encodeCall(MatchEscrow.settle, (other, bob, _sign(other, bob))));
        escrow.settle(ID, bob, _sign(ID, bob));

        assertFalse(usdc.hookSucceeded());
        assertEq(bytes4(usdc.hookResult()), ReentrancyGuard.ReentrancyGuardReentrantCall.selector);
        _assertStatus(other, MatchEscrow.Status.Active);
        assertEq(usdc.balanceOf(address(escrow)), 2 * STAKE);
    }

    // ---------------------------------------------------------------- Owner

    function test_RevertWhen_SettingsCallerIsNotOwner() public {
        bytes[6] memory calls = [
            abi.encodeCall(MatchEscrow.setResultSigner, (mallory)),
            abi.encodeCall(MatchEscrow.setFeeRecipient, (mallory)),
            abi.encodeCall(MatchEscrow.setStakeBounds, (1, 2)),
            abi.encodeCall(MatchEscrow.setTimeout, (1 hours)),
            abi.encodeCall(MatchEscrow.pause, ()),
            abi.encodeCall(MatchEscrow.unpause, ())
        ];
        for (uint256 i = 0; i < calls.length; i++) {
            vm.prank(mallory);
            (bool ok, bytes memory result) = address(escrow).call(calls[i]);
            assertFalse(ok);
            assertEq(result, abi.encodeWithSelector(Ownable.OwnableUnauthorizedAccount.selector, mallory));
        }
    }

    function test_ReplacingTheSignerInvalidatesOldSignatures() public {
        _start(ID, STAKE);
        bytes memory oldSignature = _sign(ID, bob);
        (address newSigner, uint256 newKey) = makeAddrAndKey("new signer");
        vm.expectEmit(address(escrow));
        emit MatchEscrow.ResultSignerUpdated(signer, newSigner);
        vm.prank(owner);
        escrow.setResultSigner(newSigner);

        vm.expectRevert(MatchEscrow.InvalidSignature.selector);
        escrow.settle(ID, bob, oldSignature);
        escrow.settle(ID, bob, _sign(newKey, escrow, ID, bob));
    }

    function test_OwnerCanChangeOtherSettings() public {
        address newRecipient = makeAddr("new fee recipient");
        vm.startPrank(owner);
        vm.expectEmit(address(escrow));
        emit MatchEscrow.FeeRecipientUpdated(feeRecipient, newRecipient);
        escrow.setFeeRecipient(newRecipient);
        vm.expectEmit(address(escrow));
        emit MatchEscrow.StakeBoundsUpdated(5e6, 20e6);
        escrow.setStakeBounds(5e6, 20e6);
        vm.expectEmit(address(escrow));
        emit MatchEscrow.TimeoutUpdated(24 hours);
        escrow.setTimeout(24 hours);
        vm.stopPrank();

        assertEq(escrow.minStake(), 5e6);
        assertEq(escrow.maxStake(), 20e6);
        assertEq(escrow.timeout(), 24 hours);
        _start(ID, STAKE);
        escrow.settle(ID, bob, _sign(ID, bob));
        assertEq(usdc.balanceOf(newRecipient), 400_000);
    }

    function test_RevertWhen_SettingsAreInvalid() public {
        vm.startPrank(owner);
        vm.expectRevert(MatchEscrow.InvalidAddress.selector);
        escrow.setResultSigner(address(0));
        vm.expectRevert(MatchEscrow.InvalidAddress.selector);
        escrow.setFeeRecipient(address(0));
        vm.expectRevert(MatchEscrow.InvalidAddress.selector);
        escrow.setFeeRecipient(address(escrow));
        vm.expectRevert(MatchEscrow.InvalidStakeBounds.selector);
        escrow.setStakeBounds(0, 1);
        vm.expectRevert(MatchEscrow.InvalidStakeBounds.selector);
        escrow.setStakeBounds(2, 1);
        vm.expectRevert(MatchEscrow.InvalidStakeBounds.selector);
        escrow.setStakeBounds(1, uint256(type(uint96).max) + 1);
        vm.expectRevert(MatchEscrow.InvalidTimeout.selector);
        escrow.setTimeout(15 minutes - 1);
        vm.expectRevert(MatchEscrow.InvalidTimeout.selector);
        escrow.setTimeout(24 hours + 1);
        vm.stopPrank();
    }

    function test_RevertWhen_ConstructorArgumentsAreInvalid() public {
        address token = address(usdc);
        vm.expectRevert(MatchEscrow.InvalidAddress.selector);
        new MatchEscrow(makeAddr("not a contract"), owner, signer, feeRecipient);
        vm.expectRevert(abi.encodeWithSelector(Ownable.OwnableInvalidOwner.selector, address(0)));
        new MatchEscrow(token, address(0), signer, feeRecipient);
        vm.expectRevert(MatchEscrow.InvalidAddress.selector);
        new MatchEscrow(token, owner, address(0), feeRecipient);
        vm.expectRevert(MatchEscrow.InvalidAddress.selector);
        new MatchEscrow(token, owner, signer, address(0));
    }

    function test_OwnershipTransferNeedsAcceptance() public {
        vm.prank(owner);
        escrow.transferOwnership(bob);
        assertEq(escrow.owner(), owner);
        vm.expectRevert(abi.encodeWithSelector(Ownable.OwnableUnauthorizedAccount.selector, mallory));
        vm.prank(mallory);
        escrow.acceptOwnership();
        vm.prank(bob);
        escrow.acceptOwnership();
        assertEq(escrow.owner(), bob);
    }

    // ----------------------------------------------------------------- Fuzz

    function testFuzz_PayoutPlusFeeEqualsPot(uint96 rawStake, bool player1Wins) public {
        vm.prank(owner);
        escrow.setStakeBounds(1, type(uint96).max);
        uint256 stake = bound(rawStake, 1, type(uint96).max);
        usdc.mint(alice, stake);
        usdc.mint(bob, stake);
        address winner = player1Wins ? alice : bob;

        _start(ID, stake);
        uint256 winnerBefore = usdc.balanceOf(winner);
        escrow.settle(ID, winner, _sign(ID, winner));

        uint256 payout = usdc.balanceOf(winner) - winnerBefore;
        uint256 fee = usdc.balanceOf(feeRecipient);
        assertEq(payout + fee, 2 * stake, "payout plus fee");
        assertEq(fee, 2 * stake * 200 / 10_000, "fee");
        assertEq(usdc.balanceOf(address(escrow)), 0, "escrow balance");
    }

    function testFuzz_OutsiderNeverWins(address winner) public {
        vm.assume(winner != alice && winner != bob && winner != address(0));
        _start(ID, STAKE);
        bytes memory signature = _sign(ID, winner);
        vm.expectRevert(abi.encodeWithSelector(MatchEscrow.InvalidWinner.selector, ID, winner));
        escrow.settle(ID, winner, signature);
    }

    // -------------------------------------------------------------- Helpers

    function _expectWrongStatus(MatchEscrow.Status current, MatchEscrow.Status required) private {
        vm.expectRevert(abi.encodeWithSelector(MatchEscrow.InvalidStatus.selector, ID, current, required));
    }

    function _assertEveryoneRefunded() private view {
        assertEq(usdc.balanceOf(alice), START_BALANCE, "alice");
        assertEq(usdc.balanceOf(bob), START_BALANCE, "bob");
        assertEq(usdc.balanceOf(feeRecipient), 0, "fee recipient");
        assertEq(usdc.balanceOf(address(escrow)), 0, "escrow");
    }
}
