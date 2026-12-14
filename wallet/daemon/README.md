# kaspa-wallet-daemon

A Rust implementation of `kaspawalletd`: a gRPC wallet daemon that is wire-compatible with the Go `kaspawalletd`
(`kaspad/cmd/kaspawallet/daemon`). It uses the same `kaspawalletd.proto` service and the same `wallet.proto` PST format,
so Go clients, including the `kaspawallet` CLI, connect without code changes. Functional limits are listed below.

## Not yet supported (planned)

The following Go `kaspawalletd` features are **not supported in this version** and will be added in follow-up PRs:

| Feature | Current behavior in Rust | Planned implementation |
|---|---|---|
| **Multisig** (m-of-n accounts) | `CreateUnsignedTransactions` / `Send` → `Unimplemented("only bip32 single-signature accounts are supported")`. `Sign` → `Unimplemented("multisig signing is not supported")` for inputs with more than one pubkey. `Broadcast` of already-signed multisig PSTs **works**. | Create/sign/send for wallet-core multisig accounts in Go PST format: sorted xpubs, `minimumSignatures`, cosigner partial signing, P2SH redeem script. |
| **ECDSA** (single-sig and multisig) | ECDSA accounts or the `--ecdsa` flag → `Unimplemented("Ecdsa signing is not supported yet")` for create/sign/send. `--ecdsa` only switches multisig redeem-script assembly in `Broadcast`. | ECDSA signing and PST generation, single-sig first, then multisig. Move the signature scheme from the global flag into per-transaction data (TODO in `service.rs`). |
| **Replace-by-fee** (`BumpFee`) | `BumpFee` → `Unimplemented("Bump fee is not implemented yet")`. Go CLI `bump-fee` / `bump-fee-unsigned` do not work. `BroadcastReplacement` (submitting an already-built replacement) **is implemented**. | Port Go `bump_fee.go`: fetch the mempool transaction (`GetMempoolEntry`), reselect inputs at a higher fee rate, build the replacement chain, optionally sign it, then submit through `BroadcastReplacement`. |

Other planned items:
- Import of Go `keys.json`, carrying over `lastUsedExternal/InternalIndex`.
- Wallet file lock.
- Password from an environment variable.
- Configurable RPC timeout.
- Daemon Docker image.

## API differences: Go vs Rust

Wire format: the proto package, service, method and message names are identical, and the PST bytes are interchangeable in both
directions. PSTs created by Go are signed by Rust, and the reverse.

Error codes: Go returns plain errors, which surface as gRPC `Unknown`. Rust returns typed codes:

| Code | Used for |
|---|---|
| `InvalidArgument` | bad address, amount, fee rate or PST, wrong password |
| `FailedPrecondition` | insufficient funds, max fee unsatisfiable, payment secret |
| `Unavailable` | not synced, node errors |
| `Unimplemented` | unsupported features (see above) |
| `Internal` | other errors |

Clients that match on error message text keep working for the common messages, for example
`wallet daemon is not synced yet`, `couldn't find funds to spend` and `specified from address ... does not exists`.

| RPC | Go | Rust |
|---|---|---|
| `GetBalance` | From the daemon's polled UTXO set. Pending means immature coinbase. Mempool-spent outpoints excluded. | Queries the node per call (`GetUtxosByAddresses` + `GetMempoolEntriesByAddresses`) for all tracked addresses. Same available/pending/exclusion rules. Per-address entries are sorted by address (Go returns map order). |
| `GetExternalSpendableUTXOs` | Node query, coinbase maturity, fee-per-input filter | Same. The fee per input is computed from the compute mass of a signed Schnorr P2PK input × the node's normal fee rate. |
| `CreateUnsignedTransactions` | Single-sig, multisig and ECDSA. Large sends: split transactions plus a merge transaction. `maxFee` enforced during UTXO selection. | **Single-sig Schnorr only.** Large sends: wallet-core generator chain (consolidation txs, then the final tx), 500 000 mass per tx, storage-mass-aware selection. `maxFee` enforced after generation: regenerate at `maxFee / mass`, otherwise `FailedPrecondition`. |
| `FeePolicy` validation | Rate `>= 100` sompi/gram | Rate finite and in `[100, MAX_SOMPI / 500_000]`. The node estimate is clamped to that range. `amount = 0` without `isSendAll` is rejected. Default max fee (no policy) is 1 KAS in both. |
| `ShowAddresses` | Receive indexes `1..=lastUsedExternalIndex` | Receive indexes `0..=current index` |
| `NewAddress` | Increments `lastUsedExternalIndex` in `keys.json` | Derives the next receive address in the wallet-core account (persisted in the `.wallet` file) |
| `Shutdown` | Stops the server | Same. SIGINT/SIGTERM also trigger a graceful stop, and a second signal forces exit with code 130. |
| `Broadcast` | PST or domain tx. Records used outpoints, then forces a resync. | Same input formats and used-outpoint recording (60 s expiry). No forced resync: the wallet state is updated through node notifications. |
| `BroadcastReplacement` | First tx via RBF submit, the rest normally | Same |
| `Send` | Create → sign → broadcast. On failure, the error contains the hex of all signed transactions. | **Single-sig Schnorr only.** On failure, the error lists the tx IDs already submitted. |
| `Sign` | Single-sig, multisig and ECDSA | **Single-sig Schnorr only.** Already fully signed PSTs are returned unchanged. Wallets with a BIP39 payment secret are rejected. |
| `GetVersion` | kaspad version | `kaspa-wallet-daemon` crate version |
| `BumpFee` | Implemented | **`Unimplemented`** |

Go `kaspawallet` CLI commands against the Rust daemon:

- Working: `balance`, `show-addresses`, `new-address`, `send`, `create-unsigned-transaction`, `broadcast`, `get-daemon-version`.
- Not affected by the daemon: `sign` and `parse` run locally against `keys.json`.
- Wired but not covered by end-to-end tests: `broadcast-replacement`.
- Not working: `bump-fee` and `bump-fee-unsigned`.

## Other differences from Go kaspawalletd

| Area | Go | Rust |
|---|---|---|
| Node protocol | gRPC to Go `kaspad` (`--rpcserver`, default `localhost`) | wRPC Borsh to `rusty-kaspad` (`--rpc-server`), or a public node via the resolver (`--network-id`) |
| Key storage | `~/.kaspawallet/keys.json` (`--keys-file`): plaintext xpubs, encrypted mnemonics | wallet-core `~/.kaspa/<name>.wallet`, fully encrypted, created with `kaspa-cli`. `keys.json` cannot be loaded yet. |
| Accounts | One keys file = one account (single-sig or multisig) | The wallet must contain exactly one active account. It must be BIP32 single-sig Schnorr to create or sign transactions, and account index 0 for Go PST interop (`m/44'/111111'/0'`). |
| Password | Not needed at start. Passed per request (`Send`, `Sign`, `BumpFee`). | Required at startup to decrypt storage (terminal prompt, `--password-stdin` or `--password`) **and** per request |
| Listen default | `localhost:8082` | `127.0.0.1:8082` |
| Network selection | `--testnet` / `--devnet` / `--simnet`, `--override-dag-params-file` | Taken from the node and optionally checked against `--network-id`. Mainnet, testnet-10 and testnet-12 are supported. Devnet and simnet are untested. |
| Other flags | `--wait-timeout`, `--profile` | Not available |
| Address discovery | Polls every 1 s. Scans `lastUsed + 1000`, then 100 more indexes per sync. | wallet-core UTXO notifications plus a gap-limited scan on account activation. Issued but unused addresses beyond the scan window are not watched. |
| Sync and reconnect | Polling loop | Event driven: reloads on `SyncState::synced` and on node reconnect (`UtxoProcStart`), with retries every 2 s while connected. Startup connect timeout is 30 s. |
| Wallet file lock | `TryLock` on the keys file | None. Do not run two daemons on one wallet. |
| Logging | Log files | stdout only |

## Crates and other PR changes

| Crate | Path | Purpose |
|---|---|---|
| `kaspa-wallet-daemon` | `wallet/daemon` | Binary: CLI args, wallet open, node connection, gRPC server lifecycle, signal handling |
| `kaspa-wallet-grpc-core` | `wallet/grpc/core` | Protobuf definitions (copied from Go), Go PST create/sign (`pst.rs`), PST/domain-tx → `RpcTransaction` conversion (`convert.rs`) |
| `kaspa-wallet-grpc-server` | `wallet/grpc/server` | `Kaspawalletd` service (`lib.rs`, `service.rs`), fee, UTXO, balance and mass rules (`policy.rs`) |

- `wallet/native` (`kaspa-wallet` binary) has been removed. Release workflows now ship `kaspa-wallet-daemon` and `kaspa-cli`.
  `kaspa-cli` is also copied as `kaspa-wallet`. `docker/Dockerfile.kaspa-wallet` builds `kaspa-cli`.
- `wallet-core` generator: the receiver-pays (send-all) final output uses `checked_sub` and returns `InsufficientFunds`
  instead of underflowing.
- `wallet-core`: `FeeRateEstimateBucket` fields are now `pub`.

## Build

```sh
cargo build --release --bin kaspa-wallet-daemon --bin kaspa-cli
```

## Usage

### 1. Create a wallet (once)

The daemon does not create wallets. Use `kaspa-cli`:

```sh
./target/release/kaspa-cli
# inside the CLI:
network testnet-10
wallet create        # or `wallet import`; keep a single bip32 account, no payment secret
exit
```

### 2. Start the daemon

```sh
# Own node (recommended); rusty-kaspad needs wRPC Borsh enabled, e.g. --rpclisten-borsh=default
kaspa-wallet-daemon --rpc-server ws://127.0.0.1:17210 --network-id testnet-10

# Public node via resolver (exposes wallet addresses to third parties)
kaspa-wallet-daemon --network-id mainnet
```

The wallet password is needed once at startup to decrypt the wallet file. There are three ways to pass it:

- **Terminal prompt** (default). Without `--password` or `--password-stdin` the daemon asks for the password on the
  terminal and does not echo it. Backspace erases, Enter confirms, Ctrl-C cancels, and Ctrl-D on an empty line aborts.
  Without a terminal (systemd, `docker run` without `-t`, `ssh` without `-t`) the daemon exits with an error instead of
  waiting. A daemon started in the background from a shell (`&`) is stopped by the shell until it is brought to the
  foreground.
- **`--password-stdin`**, for scripts and services. The first line of stdin is the password. A trailing line break
  (`\n` or `\r\n`) is dropped, and the rest of the input is ignored. An empty line is an empty password; input that ends
  before any line is refused. The daemon waits until the line or end of input arrives, so do not leave stdin open
  without writing to it. Text typed at a terminal with this flag is echoed, so use the prompt for interactive starts.
- **`--password`**. The password becomes part of the command line and is visible to other local users in `ps` and
  `/proc/<pid>/cmdline`, and it may end up in the shell history. Prefer one of the options above.

```sh
# Password file readable only by the daemon user
install -m 600 /dev/null ~/.kaspa/wallet-password
$EDITOR ~/.kaspa/wallet-password
kaspa-wallet-daemon --password-stdin --network-id mainnet < ~/.kaspa/wallet-password
```

systemd unit (the password file is read by systemd and passed as stdin):

```ini
[Service]
ExecStart=/usr/local/bin/kaspa-wallet-daemon --password-stdin --rpc-server ws://127.0.0.1:17110 --network-id mainnet
StandardInput=file:/etc/kaspa/wallet-password
```

Whichever way the password is passed, a password longer than 1024 bytes (whitespace included) is refused, and leading
and trailing whitespace is removed.

| Flag | Default | Description |
|---|---|---|
| `-p, --password` | prompt | Wallet storage password. Visible in `ps`; prefer the prompt or `--password-stdin`. |
| `--password-stdin` | off | Read the wallet password from the first line of stdin. Cannot be combined with `--password`. |
| `-n, --name` | `kaspa` | Wallet file name in `~/.kaspa` |
| `-s, --rpc-server` | — | wRPC Borsh URL of the node |
| `--network-id` | — | `mainnet`, `testnet-10`, `testnet-12`. Required without `--rpc-server`. Otherwise checked against the node. |
| `-l, --listen-address` | `127.0.0.1:8082` | gRPC listen address. Use `0.0.0.0:8082` for remote clients, on trusted networks only. |
| `--ecdsa` | off | Use ECDSA multisig redeem scripts in `Broadcast`. Create/sign/send return `Unimplemented` while set. |

RPCs that depend on wallet state return `Unavailable("wallet daemon is not synced yet")` until the node is synced and the
account has been scanned.

### 3. Call it

Go `kaspawallet` CLI:

```sh
kaspawallet balance -v -d localhost:8082
kaspawallet new-address -d localhost:8082
kaspawallet send -t <address> -v 1.5 -p '<password>' -d localhost:8082
kaspawallet create-unsigned-transaction -t <address> -v 1.5 -d localhost:8082
kaspawallet broadcast -F signed.hex -d localhost:8082
```

Raw gRPC (proto: `wallet/grpc/core/proto/kaspawalletd.proto`):

```sh
grpcurl -plaintext -import-path wallet/grpc/core/proto -proto kaspawalletd.proto \
  localhost:8082 kaspawalletd.kaspawalletd/GetBalance

grpcurl -plaintext -import-path wallet/grpc/core/proto -proto kaspawalletd.proto \
  -d '{"toAddress":"kaspatest:...","amount":100000000,"password":"..."}' \
  localhost:8082 kaspawalletd.kaspawalletd/Send
```

`Send`, `Sign` and `BumpFee` carry the wallet password in plaintext over unauthenticated, unencrypted gRPC. Bind the
listener to loopback or a trusted network only.

## Tests

```sh
cargo test -p kaspa-wallet-daemon -p kaspa-wallet-grpc-core -p kaspa-wallet-grpc-server
```

Coverage:

- CLI parsing
- Startup password input: stdin line parsing and limits, prompt key handling (Enter, Backspace, Ctrl-C, Ctrl-D)
- Amount and fee-rate validation, max-fee capping
- Used-outpoint expiry
- Balance computation and coinbase maturity
- Go PST round trip and signing
- PST → transaction conversion, including multisig redeem scripts
