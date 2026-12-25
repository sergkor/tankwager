// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {Ownable, Ownable2Step} from "@openzeppelin/contracts/access/Ownable2Step.sol";
import {IERC20} from "@openzeppelin/contracts/token/ERC20/IERC20.sol";
import {SafeERC20} from "@openzeppelin/contracts/token/ERC20/utils/SafeERC20.sol";
import {ECDSA} from "@openzeppelin/contracts/utils/cryptography/ECDSA.sol";
import {EIP712} from "@openzeppelin/contracts/utils/cryptography/EIP712.sol";
import {Pausable} from "@openzeppelin/contracts/utils/Pausable.sol";
import {ReentrancyGuard} from "@openzeppelin/contracts/utils/ReentrancyGuard.sol";

/// @title MatchEscrow
/// @notice Holds equal USDC stakes for 1v1 matches played off-chain. The winner takes the pot minus a fixed 2% fee.
/// @dev The game server signs each result with EIP-712. A payment the token refuses, for example to an address USDC
/// has blocked, is recorded as owed instead of reverting, so one player can never lock the other's money.
/// Supports only tokens that transfer the exact amount, as USDC does.
contract MatchEscrow is EIP712, Ownable2Step, Pausable, ReentrancyGuard {
    using SafeERC20 for IERC20;

    enum Status {
        None,
        Open,
        Active,
        Settled,
        Cancelled
    }

    /// @param player1 Creator of the match.
    /// @param activatedAt When player 2 joined, or 0.
    /// @param refundableAt When either player may take a refund, or 0. Fixed when player 2 joins.
    /// @param status Current status. An expired match becomes Cancelled, and a draw becomes Settled.
    /// @param player2 Opponent, or the zero address while Open.
    /// @param stake Deposit of each player, in token units.
    struct Match {
        address player1;
        uint40 activatedAt;
        uint40 refundableAt;
        Status status;
        address player2;
        uint96 stake;
    }

    /// @notice Fee on a won pot, in basis points. It is a constant, so it can never be raised.
    uint256 public constant FEE_BPS = 200;
    uint256 private constant BPS_DENOMINATOR = 10_000;

    /// @notice Shortest and longest timeouts the owner can set.
    uint256 public constant MIN_TIMEOUT = 15 minutes;
    uint256 public constant MAX_TIMEOUT = 24 hours;

    /// @notice EIP-712 type hash of a match result.
    bytes32 public constant RESULT_TYPEHASH = keccak256("Result(bytes32 id,address winner)");

    /// @notice The token used for stakes.
    IERC20 public immutable usdc;

    /// @notice Address whose signature decides results.
    address public resultSigner;
    /// @notice Address that receives fees.
    address public feeRecipient;
    /// @notice Smallest and largest stake for new matches, in token units.
    uint256 public minStake;
    uint256 public maxStake;
    /// @notice Seconds from activation to refund, for matches that become Active from now on.
    uint256 public timeout;

    /// @notice Payments that failed and wait for `withdraw`.
    mapping(address account => uint256 amount) public owed;
    /// @notice Sum of all `owed` amounts.
    uint256 public totalOwed;

    mapping(bytes32 id => Match) private _matches;

    event MatchCreated(bytes32 indexed id, address indexed player1, uint256 stake);
    event MatchJoined(bytes32 indexed id, address indexed player2, uint256 stake, uint256 refundableAt);
    event MatchCancelled(bytes32 indexed id, address indexed player1, uint256 stake);
    /// @param winner The winner, or the zero address for a draw.
    /// @param payout Amount for the winner, or for each player in a draw.
    /// @param fee Amount for the fee recipient.
    event MatchSettled(bytes32 indexed id, address indexed winner, uint256 payout, uint256 fee);
    event MatchExpired(bytes32 indexed id, address indexed caller, uint256 stake);
    event PaymentOwed(address indexed account, uint256 amount);
    event OwedWithdrawn(address indexed account, uint256 amount);
    event ResultSignerUpdated(address indexed previousSigner, address indexed newSigner);
    event FeeRecipientUpdated(address indexed previousRecipient, address indexed newRecipient);
    event StakeBoundsUpdated(uint256 minStake, uint256 maxStake);
    event TimeoutUpdated(uint256 timeout);

    error InvalidAddress();
    error InvalidStakeBounds();
    error InvalidTimeout();
    error MatchAlreadyExists(bytes32 id);
    error StakeOutOfBounds(uint256 stake, uint256 minStake, uint256 maxStake);
    error InvalidStatus(bytes32 id, Status current, Status required);
    error CannotJoinOwnMatch(bytes32 id);
    error NotPlayer(bytes32 id, address caller);
    error InvalidWinner(bytes32 id, address winner);
    error InvalidSignature();
    error NotExpired(bytes32 id, uint256 refundableAt);
    error NothingOwed(address account);

    /// @param usdc_ Token used for stakes.
    /// @param owner_ Account that can change settings and pause new matches.
    /// @param resultSigner_ Address of the game server's signing key.
    /// @param feeRecipient_ Address that receives fees.
    constructor(address usdc_, address owner_, address resultSigner_, address feeRecipient_)
        EIP712("MatchEscrow", "1")
        Ownable(owner_)
    {
        if (usdc_.code.length == 0) revert InvalidAddress();
        usdc = IERC20(usdc_);
        _setResultSigner(resultSigner_);
        _setFeeRecipient(feeRecipient_);
        _setStakeBounds(1e6, 100e6);
        _setTimeout(1 hours);
    }

    // ---------------------------------------------------------------- Players

    /// @notice Creates a match and deposits the caller's stake. Needs a token approval for `stake`.
    /// @dev Anyone can use any unused id first, so check the players and stake on-chain before starting a game.
    /// @param id Unique match id. Ids can never be reused.
    /// @param stake Deposit of each player, in token units.
    function createMatch(bytes32 id, uint256 stake) external nonReentrant whenNotPaused {
        Match storage m = _matches[id];
        if (m.status != Status.None) revert MatchAlreadyExists(id);
        if (stake < minStake || stake > maxStake) revert StakeOutOfBounds(stake, minStake, maxStake);

        m.player1 = msg.sender;
        // forge-lint: disable-next-line(unsafe-typecast)
        m.stake = uint96(stake); // `_setStakeBounds` keeps `maxStake` within uint96.
        m.status = Status.Open;
        emit MatchCreated(id, msg.sender, stake);

        usdc.safeTransferFrom(msg.sender, address(this), stake);
    }

    /// @notice Joins an Open match and deposits the same stake. Needs a token approval for that stake.
    /// @dev The refund deadline is fixed here, so later timeout changes do not affect this match.
    /// @param id Match to join.
    function joinMatch(bytes32 id) external nonReentrant whenNotPaused {
        Match storage m = _matches[id];
        _requireStatus(id, m.status, Status.Open);
        if (msg.sender == m.player1) revert CannotJoinOwnMatch(id);

        uint256 stake = m.stake;
        uint256 refundableAt = block.timestamp + timeout;
        m.player2 = msg.sender;
        // forge-lint: disable-next-line(unsafe-typecast)
        m.activatedAt = uint40(block.timestamp);
        // forge-lint: disable-next-line(unsafe-typecast)
        m.refundableAt = uint40(refundableAt); // `timeout` is at most a day.
        m.status = Status.Active;
        emit MatchJoined(id, msg.sender, stake, refundableAt);

        usdc.safeTransferFrom(msg.sender, address(this), stake);
    }

    /// @notice Cancels the caller's own match before anyone joins, and refunds the stake. Works while paused.
    /// @param id Match to cancel.
    function cancelMatch(bytes32 id) external nonReentrant {
        Match storage m = _matches[id];
        _requireStatus(id, m.status, Status.Open);
        if (msg.sender != m.player1) revert NotPlayer(id, msg.sender);

        uint256 stake = m.stake;
        m.status = Status.Cancelled;
        emit MatchCancelled(id, msg.sender, stake);

        _pay(msg.sender, stake);
    }

    /// @notice Pays out an Active match using a result signed by the game server. Anyone can call it, even while paused.
    /// @dev Still works after the refund deadline, until a player takes the refund.
    /// @param id Match to settle.
    /// @param winner Player 1, player 2, or the zero address for a draw, which refunds both without a fee.
    /// @param signature EIP-712 signature of `Result(id, winner)` by `resultSigner`.
    function settle(bytes32 id, address winner, bytes calldata signature) external nonReentrant {
        Match storage m = _matches[id];
        _requireStatus(id, m.status, Status.Active);

        address player1 = m.player1;
        address player2 = m.player2;
        // Checked besides the signature, so a stolen signer key cannot pay an outside address.
        if (winner != address(0) && winner != player1 && winner != player2) revert InvalidWinner(id, winner);

        (address signer, ECDSA.RecoverError err,) = ECDSA.tryRecover(hashResult(id, winner), signature);
        if (err != ECDSA.RecoverError.NoError || signer != resultSigner) revert InvalidSignature();

        uint256 stake = m.stake;
        m.status = Status.Settled;

        if (winner == address(0)) {
            emit MatchSettled(id, address(0), stake, 0);
            _pay(player1, stake);
            _pay(player2, stake);
        } else {
            uint256 pot = stake * 2;
            uint256 fee = (pot * FEE_BPS) / BPS_DENOMINATOR;
            uint256 payout = pot - fee;
            emit MatchSettled(id, winner, payout, fee);
            _pay(winner, payout);
            _pay(feeRecipient, fee);
        }
    }

    /// @notice Refunds both players of an Active match that was not settled in time. Works while paused.
    /// @param id Match to refund. The caller must be one of its players.
    function refundExpired(bytes32 id) external nonReentrant {
        Match storage m = _matches[id];
        _requireStatus(id, m.status, Status.Active);

        address player1 = m.player1;
        address player2 = m.player2;
        if (msg.sender != player1 && msg.sender != player2) revert NotPlayer(id, msg.sender);
        if (block.timestamp < m.refundableAt) revert NotExpired(id, m.refundableAt);

        uint256 stake = m.stake;
        m.status = Status.Cancelled;
        emit MatchExpired(id, msg.sender, stake);

        _pay(player1, stake);
        _pay(player2, stake);
    }

    /// @notice Collects payments to the caller that failed earlier. Works while paused.
    /// @dev Reverts while the token still refuses to pay the caller, which keeps the amount owed.
    function withdraw() external nonReentrant {
        uint256 amount = owed[msg.sender];
        if (amount == 0) revert NothingOwed(msg.sender);

        owed[msg.sender] = 0;
        totalOwed -= amount;
        emit OwedWithdrawn(msg.sender, amount);

        usdc.safeTransfer(msg.sender, amount);
    }

    // ------------------------------------------------------------------ Views

    /// @notice Returns a match. Its status is None if the id was never used.
    /// @param id Match to read.
    function getMatch(bytes32 id) external view returns (Match memory) {
        return _matches[id];
    }

    /// @notice Returns the EIP-712 digest the result signer must sign.
    /// @dev The domain includes the chain ID and this contract's address, so signatures work nowhere else.
    /// @param id Match id.
    /// @param winner Winner, or the zero address for a draw.
    function hashResult(bytes32 id, address winner) public view returns (bytes32) {
        return _hashTypedDataV4(keccak256(abi.encode(RESULT_TYPEHASH, id, winner)));
    }

    // ------------------------------------------------------------------ Owner

    /// @notice Replaces the result signer. Unused signatures of the old signer stop working at once.
    /// @param newSigner Address of the new signing key.
    function setResultSigner(address newSigner) external onlyOwner {
        _setResultSigner(newSigner);
    }

    /// @notice Changes who receives fees, including those of matches already being played.
    /// @param newRecipient New fee address.
    function setFeeRecipient(address newRecipient) external onlyOwner {
        _setFeeRecipient(newRecipient);
    }

    /// @notice Changes the stake bounds for new matches.
    /// @param newMinStake Smallest stake, above 0.
    /// @param newMaxStake Largest stake, at least `newMinStake`.
    function setStakeBounds(uint256 newMinStake, uint256 newMaxStake) external onlyOwner {
        _setStakeBounds(newMinStake, newMaxStake);
    }

    /// @notice Changes the timeout for matches that become Active from now on.
    /// @param newTimeout Seconds, from `MIN_TIMEOUT` to `MAX_TIMEOUT`.
    function setTimeout(uint256 newTimeout) external onlyOwner {
        _setTimeout(newTimeout);
    }

    /// @notice Blocks creating and joining matches. Players can always settle, cancel, refund and withdraw.
    function pause() external onlyOwner {
        _pause();
    }

    /// @notice Allows creating and joining matches again.
    function unpause() external onlyOwner {
        _unpause();
    }

    // --------------------------------------------------------------- Internal

    function _requireStatus(bytes32 id, Status current, Status required) private pure {
        if (current != required) revert InvalidStatus(id, current, required);
    }

    /// @dev Sends tokens, or records them as owed if the token refuses. Call only after updating the match status.
    function _pay(address to, uint256 amount) private {
        if (amount == 0) return;
        if (!usdc.trySafeTransfer(to, amount)) {
            owed[to] += amount;
            totalOwed += amount;
            emit PaymentOwed(to, amount);
        }
    }

    function _setResultSigner(address newSigner) private {
        if (newSigner == address(0)) revert InvalidAddress();
        emit ResultSignerUpdated(resultSigner, newSigner);
        resultSigner = newSigner;
    }

    function _setFeeRecipient(address newRecipient) private {
        // Fees sent to this contract would be lost.
        if (newRecipient == address(0) || newRecipient == address(this)) revert InvalidAddress();
        emit FeeRecipientUpdated(feeRecipient, newRecipient);
        feeRecipient = newRecipient;
    }

    function _setStakeBounds(uint256 newMinStake, uint256 newMaxStake) private {
        if (newMinStake == 0 || newMinStake > newMaxStake || newMaxStake > type(uint96).max) {
            revert InvalidStakeBounds();
        }
        minStake = newMinStake;
        maxStake = newMaxStake;
        emit StakeBoundsUpdated(newMinStake, newMaxStake);
    }

    function _setTimeout(uint256 newTimeout) private {
        if (newTimeout < MIN_TIMEOUT || newTimeout > MAX_TIMEOUT) revert InvalidTimeout();
        timeout = newTimeout;
        emit TimeoutUpdated(newTimeout);
    }
}
