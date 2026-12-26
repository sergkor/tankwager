// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {Ownable, Ownable2Step} from "@openzeppelin/contracts/access/Ownable2Step.sol";
import {IERC20} from "@openzeppelin/contracts/token/ERC20/IERC20.sol";
import {SafeERC20} from "@openzeppelin/contracts/token/ERC20/utils/SafeERC20.sol";
import {ECDSA} from "@openzeppelin/contracts/utils/cryptography/ECDSA.sol";
import {EIP712} from "@openzeppelin/contracts/utils/cryptography/EIP712.sol";
import {Pausable} from "@openzeppelin/contracts/utils/Pausable.sol";
import {ReentrancyGuard} from "@openzeppelin/contracts/utils/ReentrancyGuard.sol";
import {Odds} from "./Odds.sol";

/// @title PotEscrow
/// @notice Holds USDC for 1v1 matches played off-chain. Each player deposits any amount and risks a part of it that
/// fits their chance of winning. Everything a player can take out collects in one balance, which they claim.
/// @dev The game server signs a ticket for every seat, which fixes the player's rating, and one result per match.
/// Supports only tokens that transfer the exact amount, as USDC does.
contract PotEscrow is EIP712, Ownable2Step, Pausable, ReentrancyGuard {
    using SafeERC20 for IERC20;

    enum Status {
        None,
        Open,
        Active,
        Settled,
        Cancelled
    }

    /// @param host Creator of the match.
    /// @param hostElo Host's rating from their ticket.
    /// @param opponentElo Opponent's rating from their ticket, or 0 while Open.
    /// @param refundableAt When either player may take a refund, or 0 while Open. Fixed when the opponent joins.
    /// @param status Current status. An expired match becomes Cancelled, and a draw becomes Settled.
    /// @param opponent Second player, or the zero address while Open.
    /// @param hostDeposit What the host deposited, in token units.
    /// @param opponentDeposit What the opponent deposited, or 0 while Open.
    /// @param hostRisk Part of the host's deposit that they can lose, or 0 while Open.
    /// @param opponentRisk Part of the opponent's deposit that they can lose, or 0 while Open.
    struct Match {
        address host;
        uint16 hostElo;
        uint16 opponentElo;
        uint40 refundableAt;
        Status status;
        address opponent;
        uint64 hostDeposit;
        uint64 opponentDeposit;
        uint64 hostRisk;
        uint64 opponentRisk;
    }

    /// @notice Fee on winnings, in basis points. It is a constant, so it can never be raised.
    uint256 public constant FEE_BPS = 200;

    /// @notice Lowest minimum deposit the owner can set. It is far above the few units where rounding could make a risk zero.
    uint256 public constant LOWEST_MIN_DEPOSIT = 10_000;

    /// @notice Shortest and longest timeouts the owner can set.
    uint256 public constant MIN_TIMEOUT = 15 minutes;
    uint256 public constant MAX_TIMEOUT = 24 hours;

    /// @notice Seat numbers in tickets.
    uint8 public constant HOST_SEAT = 1;
    uint8 public constant OPPONENT_SEAT = 2;

    /// @notice EIP-712 type hashes.
    bytes32 public constant TICKET_TYPEHASH =
        keccak256("Ticket(bytes32 id,address player,uint8 seat,uint16 elo,uint40 expiresAt)");
    bytes32 public constant RESULT_TYPEHASH = keccak256("Result(bytes32 id,address winner)");

    /// @notice The token used for deposits.
    IERC20 public immutable usdc;

    /// @notice Address whose signature is needed on tickets and results.
    address public signer;
    /// @notice Address that receives fees.
    address public collector;
    /// @notice Smallest and largest new deposit, in token units.
    uint256 public minDeposit;
    uint256 public maxDeposit;
    /// @notice Seconds from joining to refund, for matches joined from now on.
    uint256 public timeout;

    /// @notice What each account can claim.
    mapping(address account => uint256 amount) public balances;
    /// @notice Sum of all balances.
    uint256 public totalBalance;

    mapping(bytes32 id => Match) private _matches;

    event MatchCreated(bytes32 indexed id, address indexed host, uint256 deposit, uint16 elo);
    event MatchJoined(
        bytes32 indexed id,
        address indexed opponent,
        uint256 deposit,
        uint16 elo,
        uint256 hostRisk,
        uint256 opponentRisk,
        uint256 refundableAt
    );
    event MatchCancelled(bytes32 indexed id, address indexed host, uint256 deposit);
    /// @param winner The winner, or the zero address for a draw.
    /// @param prize What the winner gained after the fee, or 0 for a draw.
    /// @param fee Amount for the collector.
    event MatchSettled(bytes32 indexed id, address indexed winner, uint256 prize, uint256 fee);
    event MatchExpired(bytes32 indexed id, address indexed caller);
    event BalanceCredited(bytes32 indexed id, address indexed account, uint256 amount);
    event Claimed(address indexed account, uint256 amount);
    event SignerUpdated(address indexed previousSigner, address indexed newSigner);
    event CollectorUpdated(address indexed previousCollector, address indexed newCollector);
    event DepositBoundsUpdated(uint256 minDeposit, uint256 maxDeposit);
    event TimeoutUpdated(uint256 timeout);

    error InvalidAddress();
    error InvalidDepositBounds();
    error InvalidTimeout();
    error MatchAlreadyExists(bytes32 id);
    error DepositOutOfBounds(uint256 deposit, uint256 minDeposit, uint256 maxDeposit);
    error InvalidStatus(bytes32 id, Status current, Status required);
    error CannotJoinOwnMatch(bytes32 id);
    error NotPlayer(bytes32 id, address caller);
    error InvalidWinner(bytes32 id, address winner);
    error TicketExpired(uint256 expiresAt);
    error InvalidSignature();
    error NotExpired(bytes32 id, uint256 refundableAt);
    error NothingToClaim(address account);

    /// @param usdc_ Token used for deposits.
    /// @param owner_ Account that can change settings and pause new matches.
    /// @param signer_ Address of the key that signs tickets and results.
    /// @param collector_ Address that receives fees.
    constructor(address usdc_, address owner_, address signer_, address collector_)
        EIP712("PotEscrow", "1")
        Ownable(owner_)
    {
        if (usdc_.code.length == 0) revert InvalidAddress();
        usdc = IERC20(usdc_);
        _setSigner(signer_);
        _setCollector(collector_);
        _setDepositBounds(1e6, 100e6);
        _setTimeout(1 hours);
    }

    // ---------------------------------------------------------------- Players

    /// @notice Creates a match and deposits for the host. Needs a token approval for `deposit`.
    /// @param id Unique match id from the ticket. Ids can never be reused.
    /// @param deposit Amount to deposit, in token units.
    /// @param elo Caller's rating from the ticket.
    /// @param expiresAt Last second in which the ticket is valid.
    /// @param signature EIP-712 signature of the caller's ticket for seat 1.
    function createMatch(bytes32 id, uint256 deposit, uint16 elo, uint40 expiresAt, bytes calldata signature)
        external
        nonReentrant
        whenNotPaused
    {
        Match storage m = _matches[id];
        if (m.status != Status.None) revert MatchAlreadyExists(id);
        _checkDeposit(deposit);
        _checkTicket(id, HOST_SEAT, elo, expiresAt, signature);

        m.host = msg.sender;
        m.hostElo = elo;
        // forge-lint: disable-next-line(unsafe-typecast)
        m.hostDeposit = uint64(deposit); // `_setDepositBounds` keeps `maxDeposit` within uint64.
        m.status = Status.Open;
        emit MatchCreated(id, msg.sender, deposit, elo);

        usdc.safeTransferFrom(msg.sender, address(this), deposit);
    }

    /// @notice Joins an Open match with any deposit within the limits. Needs a token approval for `deposit`.
    /// @dev Fixes both risks and the refund deadline. What a player does not risk is added to their balance at once.
    /// @param id Match to join.
    /// @param deposit Amount to deposit, in token units. It can differ from the host's.
    /// @param elo Caller's rating from the ticket.
    /// @param expiresAt Last second in which the ticket is valid.
    /// @param signature EIP-712 signature of the caller's ticket for seat 2.
    function joinMatch(bytes32 id, uint256 deposit, uint16 elo, uint40 expiresAt, bytes calldata signature)
        external
        nonReentrant
        whenNotPaused
    {
        Match storage m = _matches[id];
        _requireStatus(id, m.status, Status.Open);
        address host = m.host;
        if (msg.sender == host) revert CannotJoinOwnMatch(id);
        _checkDeposit(deposit);
        _checkTicket(id, OPPONENT_SEAT, elo, expiresAt, signature);

        uint256 hostDeposit = m.hostDeposit;
        (uint256 hostRisk, uint256 opponentRisk) = Odds.risks(hostDeposit, m.hostElo, deposit, elo);
        uint256 refundableAt = block.timestamp + timeout;
        m.opponent = msg.sender;
        m.opponentElo = elo;
        // Deposits fit in uint64, a risk is never above its deposit, and `timeout` is at most a day.
        // forge-lint: disable-start(unsafe-typecast)
        m.opponentDeposit = uint64(deposit);
        m.hostRisk = uint64(hostRisk);
        m.opponentRisk = uint64(opponentRisk);
        m.refundableAt = uint40(refundableAt);
        // forge-lint: disable-end(unsafe-typecast)
        m.status = Status.Active;
        emit MatchJoined(id, msg.sender, deposit, elo, hostRisk, opponentRisk, refundableAt);

        _credit(id, host, hostDeposit - hostRisk);
        _credit(id, msg.sender, deposit - opponentRisk);
        usdc.safeTransferFrom(msg.sender, address(this), deposit);
    }

    /// @notice Cancels the caller's own match before anyone joins, and returns the deposit. Works while paused.
    /// @param id Match to cancel.
    function cancelMatch(bytes32 id) external nonReentrant {
        Match storage m = _matches[id];
        _requireStatus(id, m.status, Status.Open);
        if (msg.sender != m.host) revert NotPlayer(id, msg.sender);

        uint256 deposit = m.hostDeposit;
        m.status = Status.Cancelled;
        emit MatchCancelled(id, msg.sender, deposit);

        _pay(id, msg.sender, deposit);
    }

    /// @notice Finishes an Active match with a signed result. Anyone can call it, even while paused.
    /// @dev Still works after the refund deadline, until a player takes the refund.
    /// @param id Match to settle.
    /// @param winner The host, the opponent, or the zero address for a draw, which returns both risks without a fee.
    /// @param signature EIP-712 signature of `Result(id, winner)` by `signer`.
    function settle(bytes32 id, address winner, bytes calldata signature) external nonReentrant {
        Match storage m = _matches[id];
        _requireStatus(id, m.status, Status.Active);

        address host = m.host;
        address opponent = m.opponent;
        // Checked besides the signature, so a stolen signer key cannot pay an outside address.
        if (winner != address(0) && winner != host && winner != opponent) revert InvalidWinner(id, winner);
        _checkSignature(hashResult(id, winner), signature);

        uint256 hostRisk = m.hostRisk;
        uint256 opponentRisk = m.opponentRisk;
        m.status = Status.Settled;

        if (winner == address(0)) {
            emit MatchSettled(id, address(0), 0, 0);
            _credit(id, host, hostRisk);
            _credit(id, opponent, opponentRisk);
        } else {
            (uint256 winnerRisk, uint256 loserRisk) =
                winner == host ? (hostRisk, opponentRisk) : (opponentRisk, hostRisk);
            uint256 fee = loserRisk * FEE_BPS / Odds.BPS;
            uint256 prize = loserRisk - fee;
            emit MatchSettled(id, winner, prize, fee);
            _credit(id, winner, winnerRisk + prize);
            _pay(id, collector, fee);
        }
    }

    /// @notice Returns both risks of an Active match that was not settled in time. Works while paused.
    /// @param id Match to refund. The caller must be one of its players.
    function refundExpired(bytes32 id) external nonReentrant {
        Match storage m = _matches[id];
        _requireStatus(id, m.status, Status.Active);

        address host = m.host;
        address opponent = m.opponent;
        if (msg.sender != host && msg.sender != opponent) revert NotPlayer(id, msg.sender);
        if (block.timestamp < m.refundableAt) revert NotExpired(id, m.refundableAt);

        m.status = Status.Cancelled;
        emit MatchExpired(id, msg.sender);

        _credit(id, host, m.hostRisk);
        _credit(id, opponent, m.opponentRisk);
    }

    /// @notice Sends the caller their whole balance. Works while paused.
    /// @dev Reverts while the token refuses to pay the caller, which keeps the balance.
    function claim() external nonReentrant {
        uint256 amount = balances[msg.sender];
        if (amount == 0) revert NothingToClaim(msg.sender);

        balances[msg.sender] = 0;
        totalBalance -= amount;
        emit Claimed(msg.sender, amount);

        usdc.safeTransfer(msg.sender, amount);
    }

    // ------------------------------------------------------------------ Views

    /// @notice Returns a match. Its status is None if the id was never used.
    /// @param id Match to read.
    function getMatch(bytes32 id) external view returns (Match memory) {
        return _matches[id];
    }

    /// @notice Chance that a player beats an opponent, in basis points.
    /// @param elo Player's rating.
    /// @param opponentElo Opponent's rating.
    function winChance(uint16 elo, uint16 opponentElo) external pure returns (uint256) {
        return Odds.winChance(elo, opponentElo);
    }

    /// @notice What each player would risk, calculated exactly as `joinMatch` does it.
    /// @param hostDeposit Host's deposit, in token units.
    /// @param hostElo Host's rating.
    /// @param opponentDeposit Opponent's deposit, in token units.
    /// @param opponentElo Opponent's rating.
    function quote(uint64 hostDeposit, uint16 hostElo, uint64 opponentDeposit, uint16 opponentElo)
        external
        pure
        returns (uint256 hostRisk, uint256 opponentRisk)
    {
        return Odds.risks(hostDeposit, hostElo, opponentDeposit, opponentElo);
    }

    /// @notice Returns the EIP-712 digest the signer must sign to give a player a seat.
    /// @dev The domain includes the chain ID and this contract's address, so signatures work nowhere else.
    /// @param id Match id.
    /// @param player Wallet that may use the ticket.
    /// @param seat `HOST_SEAT` or `OPPONENT_SEAT`.
    /// @param elo Player's rating.
    /// @param expiresAt Last second in which the ticket is valid.
    function hashTicket(bytes32 id, address player, uint8 seat, uint16 elo, uint40 expiresAt)
        public
        view
        returns (bytes32)
    {
        return _hashTypedDataV4(keccak256(abi.encode(TICKET_TYPEHASH, id, player, seat, elo, expiresAt)));
    }

    /// @notice Returns the EIP-712 digest the signer must sign to finish a match.
    /// @param id Match id.
    /// @param winner Winner, or the zero address for a draw.
    function hashResult(bytes32 id, address winner) public view returns (bytes32) {
        return _hashTypedDataV4(keccak256(abi.encode(RESULT_TYPEHASH, id, winner)));
    }

    // ------------------------------------------------------------------ Owner

    /// @notice Replaces the signer. Unused signatures of the old signer stop working at once.
    /// @param newSigner Address of the new signing key.
    function setSigner(address newSigner) external onlyOwner {
        _setSigner(newSigner);
    }

    /// @notice Changes who receives fees, including those of matches already being played.
    /// @param newCollector New fee address.
    function setCollector(address newCollector) external onlyOwner {
        _setCollector(newCollector);
    }

    /// @notice Changes the limits for new deposits, including those that join matches already open.
    /// @param newMinDeposit Smallest deposit, at least `LOWEST_MIN_DEPOSIT`.
    /// @param newMaxDeposit Largest deposit, at least `newMinDeposit`.
    function setDepositBounds(uint256 newMinDeposit, uint256 newMaxDeposit) external onlyOwner {
        _setDepositBounds(newMinDeposit, newMaxDeposit);
    }

    /// @notice Changes the timeout for matches joined from now on.
    /// @param newTimeout Seconds, from `MIN_TIMEOUT` to `MAX_TIMEOUT`.
    function setTimeout(uint256 newTimeout) external onlyOwner {
        _setTimeout(newTimeout);
    }

    /// @notice Blocks creating and joining matches. Players can always settle, cancel, refund and claim.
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

    function _checkDeposit(uint256 deposit) private view {
        if (deposit < minDeposit || deposit > maxDeposit) revert DepositOutOfBounds(deposit, minDeposit, maxDeposit);
    }

    function _checkTicket(bytes32 id, uint8 seat, uint16 elo, uint40 expiresAt, bytes calldata signature) private view {
        if (block.timestamp > expiresAt) revert TicketExpired(expiresAt);
        _checkSignature(hashTicket(id, msg.sender, seat, elo, expiresAt), signature);
    }

    function _checkSignature(bytes32 digest, bytes calldata signature) private view {
        (address recovered, ECDSA.RecoverError err,) = ECDSA.tryRecover(digest, signature);
        if (err != ECDSA.RecoverError.NoError || recovered != signer) revert InvalidSignature();
    }

    function _credit(bytes32 id, address account, uint256 amount) private {
        if (amount == 0) return;
        balances[account] += amount;
        totalBalance += amount;
        emit BalanceCredited(id, account, amount);
    }

    /// @dev Sends tokens, or adds them to the balance if the token refuses. Call only after updating the status.
    function _pay(bytes32 id, address to, uint256 amount) private {
        if (amount == 0) return;
        if (!usdc.trySafeTransfer(to, amount)) _credit(id, to, amount);
    }

    function _setSigner(address newSigner) private {
        if (newSigner == address(0)) revert InvalidAddress();
        emit SignerUpdated(signer, newSigner);
        signer = newSigner;
    }

    function _setCollector(address newCollector) private {
        // Fees sent to this contract would be lost.
        if (newCollector == address(0) || newCollector == address(this)) revert InvalidAddress();
        emit CollectorUpdated(collector, newCollector);
        collector = newCollector;
    }

    function _setDepositBounds(uint256 newMinDeposit, uint256 newMaxDeposit) private {
        if (newMinDeposit < LOWEST_MIN_DEPOSIT || newMinDeposit > newMaxDeposit || newMaxDeposit > type(uint64).max) {
            revert InvalidDepositBounds();
        }
        minDeposit = newMinDeposit;
        maxDeposit = newMaxDeposit;
        emit DepositBoundsUpdated(newMinDeposit, newMaxDeposit);
    }

    function _setTimeout(uint256 newTimeout) private {
        if (newTimeout < MIN_TIMEOUT || newTimeout > MAX_TIMEOUT) revert InvalidTimeout();
        timeout = newTimeout;
        emit TimeoutUpdated(newTimeout);
    }
}
