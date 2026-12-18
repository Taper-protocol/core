# Taper Protocol (`$TAPR`) — Core

A permissionless, stateless Solana program that turns the **Token-2022 transfer fee** of any compatible mint into a **burn + harvester reward**: 80% of every harvested fee is burned forever, 20% is paid to whoever triggers the harvest.

- **Program ID:** `TaPR2bZ65dndU7m8HC1UZ4vT9Lb3XF7UGnGsmQBMDF6` (Solana mainnet)
- **Framework:** Anchor 1.2.x, Token-2022
- **Build:** reproducible and verified with `solana-verify` (see [Verification](#verified-build))
- **Status:** unaudited, independent audit being sought — see [Audit readiness](#audit-readiness)

> **Disclaimer.** Experimental software, provided as is, without warranty. Nothing here is financial advice or a promise of price or returns. Read the code and verify the on-chain state yourself.

---

## Contents

1. [How it works](#how-it-works)
2. [Economics](#economics)
3. [Deployed addresses and status](#deployed-addresses-and-status)
4. [Mint requirements: what must be locked for the burn scheme to work](#mint-requirements)
5. [Connecting a token](#connecting-a-token)
6. [Harvesting](#harvesting)
7. [Using the program directly (integrators)](#using-the-program-directly)
8. [Security model and trust assumptions](#security-model-and-trust-assumptions)
9. [Known limitations and design notes](#known-limitations-and-design-notes)
10. [Build and verification](#verified-build)
11. [Testing](#testing)
12. [Audit readiness](#audit-readiness)
13. [Repository structure](#repository-structure)
14. [Security contact](#security-contact)

---

## How it works

Token-2022's `TransferFeeConfig` extension withholds a small fee on every transfer. The withheld amount sits on the **recipient's token account** until somebody moves it to the mint and the mint's **withdraw-withheld authority** withdraws it. Taper makes that authority a **program-derived address (PDA)** that no human controls, and gives the PDA exactly one job: split what it withdraws between a burn and the caller.

```text
 transfers ──► fee withheld on token accounts
                       │
        harvest_and_distribute (anyone can call)
                       │
   1. harvest_withheld_tokens_to_mint(source accounts)   permissionless Token-2022 call
   2. withdraw_withheld_tokens_from_mint ──► vault       PDA signs as withdraw authority
   3. total = vault balance
   4. burn  = floor(total × 80 / 100)
   5. burn(burn) from vault                              PDA signs
   6. transfer_checked(total − burn) vault ──► caller    PDA signs
   7. emit DistributionEvent
```

The program has **one instruction, no stored state, no admin, no configuration and no fee-recipient account.** It cannot move tokens anywhere except to the burn and to the caller's own token account.

### Instruction: `harvest_and_distribute`

| # | Account | Mut | Signer | Constraint |
|---|---------|-----|--------|-----------|
| 1 | `caller` | yes | yes | Pays the transaction fee, receives the reward |
| 2 | `mint` | yes | no | Token-2022 mint with `TransferFeeConfig` whose withdraw-withheld authority is the PDA |
| 3 | `vault` | yes | no | Canonical ATA of `vault_authority` for `mint` under Token-2022 (verified by derivation) |
| 4 | `vault_authority` | no | no | PDA, seeds `["vault-authority"]` |
| 5 | `caller_token_account` | yes | no | Token account of `mint`, owner = `caller` |
| 6 | `token_program` | no | no | Must equal the Token-2022 program ID |
| … | `remaining_accounts` | yes | no | Token accounts of `mint` to harvest fees from (at least one required) |

**Errors**

| Code | Name | Meaning |
|------|------|---------|
| 6000 | `NoAccountsToHarvest` | `remaining_accounts` is empty |
| 6001 | `NothingToDistribute` | The vault is empty after harvesting and withdrawing |
| 6002 | `MathOverflow` | Share computation overflowed (cannot happen for any `u64` input; defensive) |

**Event** (`DistributionEvent`): `mint`, `total_collected`, `burned`, `caller_reward`, `caller`. The `mint` field lets one indexer follow every token attached to the program.

If all fees are already on the mint (for example someone called Token-2022's permissionless harvest directly), pass any token account of the mint — such as the vault itself — as the single remaining account.

---

## Economics

For the reference token the transfer fee is **0.05% (5 bps)**. The program is rate-agnostic: it splits whatever is withheld, 80/20, regardless of the rate chosen when the mint was created.

| Share | % of fee | % of transfer volume (at 5 bps) |
|-------|---------:|--------------------------------:|
| Burned | 80% | 0.04% |
| Harvester reward | 20% | 0.01% |
| **Fee total** | 100% | 0.05% |

**Worked example.** A transfer of 1,000 TAPR withholds 0.5 TAPR on the recipient. A harvest then burns 0.4 TAPR and pays 0.1 TAPR to the caller. The reward transfer is itself subject to the transfer fee (0.00005 TAPR), which stays withheld on the caller's account and is collected by the next harvest, so the caller nets 0.09995 TAPR.

Rules worth knowing:

- **Supply falls at harvest time, not at transfer time.** Withheld fees count toward supply until somebody harvests. If nobody harvests, nothing is burned. The 20% reward is the incentive to harvest.
- **Burn per volume.** Burned amount ≈ 0.04% of the *harvested* transfer volume at 5 bps. Burning 1% of a 21,000,000 supply (210,000 TAPR) takes about 525,000,000 TAPR of transfer volume.
- **Rounding.** `burn = floor(total × 80 / 100)` computed in `u128`; the remainder goes to the caller, so burn + reward always equals the total. For a total of `1` raw unit, nothing is burned and the caller gets `1`.
- **Fee cap.** Token-2022 caps the fee per transfer at the mint's *maximum fee*. Size it so the cap never binds: `max_fee ≥ total_supply × bps / 10_000`. For TAPR that is 10,500 TAPR (`10500000000000` raw), which equals 0.05% of the whole supply, so even a transfer of the entire supply pays the full 0.05%.
- **Harvester profitability.** A harvester earns 0.01% of the volume it harvests and pays the Solana transaction fee (about 0.000005 SOL base plus any priority fee). Harvesting is worthwhile only when the reward, converted to SOL, exceeds that cost. `scripts/harvest_taper.js` has a `MIN_REWARD` setting for this.

---

## Deployed addresses and status

Network: **Solana mainnet-beta.**

| Item | Value |
|------|-------|
| Program | `TaPR2bZ65dndU7m8HC1UZ4vT9Lb3XF7UGnGsmQBMDF6` |
| Vault authority PDA | `Gu4LppeRaCM3iHVnuWwMoEFsJNoJ4P1n9phzM6kksu9c` (seeds `["vault-authority"]`, canonical bump 254) |
| TAPR mint | `DnJWzZBpcpjwqut4JmGWERCR8CKeK5iNba9WJinwTAPR` (9 decimals, supply 21,000,000) |
| TAPR vault (ATA of the PDA) | `FRaTVZMhvBTPhRm1ygqsZdnf9waqx3G65uRHecxgrXsP` |
| Deployment transaction | `2gdtvcUGLe4QmCwm1GL3SKVUSDvU3hwMgY5oCny4Y6YpbAgmo1Fds1kMGbX8m6QCcKvJgRTCqo5DhjhTktsvRr7q` |
| First mainnet harvest | `BoY2UPyEHgnpVx2Mhy5KfiLS5pAYfdDVW5KJmctfgZEnvszK6H5ByV31d6YHLHks2u5f6sfaQWHTiFnMHm8U4oE` |
| IDL / metadata account | `3fCEwXyN7y26TqPNohgPYGPkyLwnzcmE8d5QGbLvhFUi` |
| Token metadata (JSON) | `https://arweave.net/7NJtdq885hnJLwz1aXMYEoYHh0q3FVL-carI2531VQg` |

**Reference token: authority status** *(keep this table in sync with the chain; check with `spl-token display <MINT> -um` and `solana program show <PROGRAM_ID> -um`)*

| Authority | Target | Status |
|-----------|--------|--------|
| Withdraw-withheld authority | PDA `Gu4Lpp…su9c` | ✅ done |
| Freeze authority | none | ✅ never set |
| Mint authority | revoked | ⏳ pending |
| Transfer-fee config authority | revoked | ⏳ pending |
| Token metadata update authority | revoked (last) | ⏳ pending |
| Program upgrade authority | revoked (`--final`) | ⏳ pending |

Until the pending rows are done, the corresponding guarantees (fixed supply, fixed fee, immutable program) are **intentions, not facts**. Verify before relying on them.

---

## Mint requirements

The burn scheme only deflates the supply if nobody can undo it. The program cannot enforce these properties — they are properties of the **mint**. Check them for any token you consider using or holding.

### Required

| Property | Why |
|----------|-----|
| `TransferFeeConfig` extension present | It is the source of the fees. It must be set when the mint is created; Token-2022 does not allow adding it to an existing mint. |
| Withdraw-withheld authority = PDA `Gu4Lpp…su9c` | Otherwise the program cannot withdraw the fees (the instruction fails). |

### Must be absent or permanently revoked (for the deflation guarantee)

| Property | What goes wrong if it exists |
|----------|------------------------------|
| **Mint authority** | New tokens can be minted, cancelling any burn. Revoke it after the full supply is minted. |
| **Freeze authority** | The vault or any holder can be frozen. A frozen vault blocks harvesting; a frozen holder cannot move funds. |
| **Transfer-fee config authority** | The fee can be raised (draining holders) or set to 0 (stopping the burn). Revoke it. |
| **Permanent delegate** | The delegate can burn or move tokens from *any* account, including the vault. Cannot be removed later; the mint must be created without it. |
| **Pausable extension (pause authority)** | The mint can be paused, which blocks transfers and burns. Must be absent, or the authority revoked while the mint is unpaused. |
| **Default account state = frozen** | New accounts (vault, caller) start frozen. Must be `Initialized`. |
| **Mint close authority** | Can close a mint whose supply reached zero. Should be absent. |
| Metadata / pointer update authorities | Do not affect the economics but let the issuer change name, symbol or image. Revoke them at finalization for full immutability. |

### Not supported

| Property | Behavior |
|----------|----------|
| **Transfer hook (a hook program set)** | The program does not pass a hook's extra accounts, so the distribution transfer cannot complete and the instruction fails. |
| **Confidential transfer / confidential transfer fee** | Only public (non-confidential) withheld fees are handled. Confidential fees are out of scope. |
| **Non-transferable** | Nothing is ever withheld, so there is nothing to harvest. |

### Compatible

Metadata pointer, token metadata, group and member pointers, interest-bearing and scaled-UI-amount (display only), and ordinary Token-2022 accounts. The caller's token account must not require incoming memos (`MemoTransfer`), or the reward transfer will fail.

> The "unsupported" and "dangerous" lists come from reading the code and the Token-2022 specification. Only the plain `TransferFeeConfig` setup used by TAPR is covered by the automated tests. Test any other configuration on devnet before attaching real value.

### How to check a mint

```bash
spl-token display <MINT> -um
```

Read these lines: `Mint authority`, `Freeze authority`, under *Transfer fees* — `Config authority` and `Withdrawal authority`, and the list of extensions. A compatible, locked mint shows `Mint authority: (not set)`, `Freeze authority: (not set)`, `Config authority: (not set)`, `Withdrawal authority: Gu4LppeRaCM3iHVnuWwMoEFsJNoJ4P1n9phzM6kksu9c`, and no permanent delegate, pausable, transfer hook, confidential or default-state extension.

---

## Connecting a token

Any Token-2022 mint can use the program; there is no registry and no permission. The vault authority PDA is the same for every mint, and each mint gets its own vault (the PDA's ATA).

### Warning: handing over the authority is irreversible

Once the withdraw-withheld authority is the PDA, **only this program can withdraw fees, and it can only burn them or pay the caller.** The program has no instruction to give the authority back. The token's creator gives up the fee revenue permanently. Do this on devnet first.

### New token

```bash
# 1. Create a Token-2022 mint with a transfer fee (example: 5 bps, 9 decimals).
#    Size --transfer-fee-maximum-fee as total_supply_raw * bps / 10000 so the cap never binds.
spl-token create-token --program-2022 --decimals 9 \
  --transfer-fee-basis-points 5 \
  --transfer-fee-maximum-fee <MAX_FEE_RAW> \
  --enable-metadata

# 2. Create an account and mint the entire supply.
spl-token create-account <MINT>
spl-token mint <MINT> <SUPPLY>

# 3. Hand the fee withdrawal to the program's PDA (irreversible).
spl-token authorize <MINT> withheld-withdraw Gu4LppeRaCM3iHVnuWwMoEFsJNoJ4P1n9phzM6kksu9c

# 4. Lock the rest (each step is irreversible).
spl-token authorize <MINT> mint --disable
spl-token authorize <MINT> transfer-fee-config --disable
# Revoke metadata update authority last, once the metadata is final.

# 5. Verify.
spl-token display <MINT>
```

Do not create the mint with a freeze authority, permanent delegate, pausable, transfer hook or default-frozen state (see [Mint requirements](#mint-requirements)).

### Existing token

- **The mint has `TransferFeeConfig`:** the *current withdraw-withheld authority* signs step 3 above. Then review every other authority in the table above; if the issuer keeps the mint, freeze or fee-config authority, the scheme does not give holders the guarantee described here.
- **The mint has no `TransferFeeConfig`:** it cannot be attached. Extensions are fixed at mint creation. The options are a new token, or a liquidity pool that pairs the existing token with a compatible one such as TAPR.
- **The vault:** the first harvest needs the PDA's ATA for the mint. `scripts/harvest_taper.js` creates it automatically (idempotent, the caller pays about 0.002 SOL of rent). To create it by hand: `spl-token create-account <MINT> --owner Gu4LppeRaCM3iHVnuWwMoEFsJNoJ4P1n9phzM6kksu9c`.

---

## Harvesting

Anyone can harvest. The script `scripts/harvest_taper.js` finds all token accounts of the mint with withheld fees, simulates the transaction, asks for confirmation on mainnet and prints the result.

```bash
cd scripts
npm install @solana/web3.js@1 @solana/spl-token
cp .env.example .env && chmod 600 .env     # then edit .env
node harvest_taper.js --dry                # checks and simulation only
node harvest_taper.js                      # sends the transaction(s)
```

Settings live in `.env` (never commit it; it holds your RPC key): `CLUSTER`, `RPC_URL`, `MINT`, `WALLET_PATH`, `PRIORITY_FEE`, `MIN_REWARD`, `EXTRA_SOURCES`. Values set in the shell override `.env`.

Details:

- Up to 20 source accounts per transaction (transaction size limit); more are split into several calls.
- Use an RPC provider that supports account scans for Token-2022 (for example Helius); public endpoints may fail or return incomplete results. `EXTRA_SOURCES` lets you add token accounts by hand.
- The script refuses to run if the RPC points to a different network than `CLUSTER`, or if the mint's withdraw authority is not the PDA.
- Several harvesters may race; only one transaction wins a given batch, the others fail harmlessly.

---

## Using the program directly

No SDK is required. Instruction data is the 8-byte Anchor discriminator and nothing else:

```text
discriminator = sha256("global:harvest_and_distribute")[0..8] = a16dd27e0c98280f
event discriminator (DistributionEvent) = 0f8fcccc2a318bfc
```

Event layout (little-endian, after the discriminator): `mint` (32 bytes) · `total_collected` (u64) · `burned` (u64) · `caller_reward` (u64) · `caller` (32 bytes). It is emitted as a `Program data:` log line.

The IDL is published on-chain with [`program-metadata`](https://github.com/solana-program/program-metadata) (`seed: idl`). Anchor clients can also load it from `target/idl/taper_protocol.json` after `anchor idl build`.

---

## Security model and trust assumptions

**What the program guarantees (by construction)**

- No admin, owner or configuration; the program owns no accounts and holds no state.
- The PDA signs only for Token-2022 CPIs on the mint and vault passed in: withdrawing withheld fees, one burn, one transfer to the caller.
- The vault must be the canonical Token-2022 ATA of the PDA for the given mint; no other PDA-owned account can be substituted.
- The reward goes only to a token account owned by the signing caller.
- Shares are computed in `u128`; burn + reward always equals the total; a failed step reverts the whole transaction (no partial distribution).
- Only the Token-2022 program ID is accepted for `token_program`.

**What it does not guarantee (trust assumptions)**

1. **Mint properties are not checked by the program.** A mint with a surviving mint authority, freeze authority or permanent delegate undermines the scheme; the program will still run. See [Mint requirements](#mint-requirements).
2. **The program upgrade authority.** While it exists, whoever holds it can replace the code and, since the PDA is a withdraw authority, redirect the fees. The immutability claim is true only after the authority is revoked. Check `solana program show`.
3. **One PDA for all mints.** Isolation between mints comes from per-mint vaults and from every CPI being scoped to the mint passed in. This is one of the areas we ask auditors to review.
4. **Irreversibility.** Handing a mint's withdraw authority to the PDA cannot be undone.

---

## Known limitations and design notes

- **Vault donations are distributed.** The program splits the vault's *entire balance*, not only freshly withdrawn fees. Tokens sent directly to the vault are burned (80%) and paid to the next harvester (20%).
- **Reward net of fee.** The reward transfer pays the transfer fee; the remainder stays withheld on the caller's account until the next harvest.
- **`remaining_accounts` are not validated by the program.** Token-2022's harvest instruction validates and skips accounts that do not belong to the mint. A useless account only wastes the caller's own fee.
- **Front-running and competition.** Harvesting is permissionless, so searchers can copy a pending harvest and take the reward. This is inherent in the design.
- **No harvest, no burn.** If nobody harvests, withheld fees stay on holders' accounts and supply does not fall.
- **Emission is not touched by the program.** Supply is fixed only if the mint authority is revoked (see status table).
- **Source line numbers affect the binary.** Even a comment change can change the compiled program (Anchor embeds source locations in error metadata). Because the deployed hash is verified, cosmetic clean-ups are deferred to the next real release. One cosmetic Clippy warning is left on purpose for this reason.

---

## Verified build

The deployed program was built with [`solana-verify`](https://github.com/Ellipsis-Labs/solana-verifiable-build) in Docker and verified on-chain by the OtterSec verification service. A fresh clone of the pinned commit reproduces the on-chain hash.

| Item | Value |
|------|-------|
| Verified commit | `b8804862452340c1b6b9b7a6955a9628c8153386` |
| Executable hash (SHA-256) | `5b593beacee36a9e966458a24502ecc962899d31a5daa26d67d99b23a387d470` |
| Toolchain | Solana / Agave 4.3.0, SBPF v3 |
| Dependencies | `Cargo.lock` is committed and must not change between audit and deployment |

Reproduce it:

```bash
git clone https://github.com/Taper-protocol/core && cd core
git checkout b8804862452340c1b6b9b7a6955a9628c8153386
docker pull solanafoundation/solana-verifiable-build:4.3.0
solana-verify build --library-name taper_protocol --arch v3 \
  --base-image "$(docker inspect --format '{{index .RepoDigests 0}}' solanafoundation/solana-verifiable-build:4.3.0)"
solana-verify get-executable-hash target/deploy/taper_protocol.so
solana-verify get-program-hash -um TaPR2bZ65dndU7m8HC1UZ4vT9Lb3XF7UGnGsmQBMDF6
```

Both hashes must equal `5b593bea…d470`. To check against the registry:

```bash
solana-verify verify-from-repo -um --arch v3 --base-image "<image digest from above>" \
  --program-id TaPR2bZ65dndU7m8HC1UZ4vT9Lb3XF7UGnGsmQBMDF6 \
  https://github.com/Taper-protocol/core \
  --commit-hash b8804862452340c1b6b9b7a6955a9628c8153386 --library-name taper_protocol
```

Notes: the Solana version must be set in the root `Cargo.toml` (`[workspace.metadata.cli] solana = "4.3.0"`); on-chain verification needed an explicit `--base-image` for this toolchain version; do not run `anchor build` or `cargo build-sbf` after `solana-verify build` in the same folder, because they overwrite the `.so`.

---

## Testing

```bash
# Integration tests: the real compiled program inside LiteSVM, with the real
# Token-2022 and Associated Token programs.
cargo build-sbf --arch v0 --sbf-out-dir /tmp/taper-v0
TAPER_SO=/tmp/taper-v0/taper_protocol.so cargo test --test invariants
```

The integration tests (`programs/taper-protocol/tests/invariants.rs`) cover:

| Test | Checks |
|------|--------|
| `happy_path_splits_80_20_and_empties_vault` | Event content, supply drops by exactly the burn, vault is empty, reward and the fee on the reward are accounted for |
| `conservation_for_many_amounts` | The same invariants for amounts from 1 raw unit to 900,000 TAPR |
| `second_call_with_same_sources_has_nothing_to_distribute` | A repeat call fails with `NothingToDistribute` |
| `fee_withheld_on_reward_is_collected_by_next_harvest` | The fee withheld on the reward is picked up by the next harvest |
| `rejects_empty_remaining_accounts` | `NoAccountsToHarvest` |
| `nothing_collected_means_error_and_no_state_change` | `NothingToDistribute`, no state change |
| `rejects_legacy_token_program` | The legacy SPL Token program is refused |
| `rejects_vault_that_is_not_the_pda_ata` | A substituted vault is refused; nothing moves |
| `rejects_caller_token_account_owned_by_someone_else` | A foreign reward account is refused |
| `mint_without_pda_authority_fails_atomically` | A mint whose authority is not the PDA fails and rolls back completely |

Sanity check of the tests themselves: changing the burn share in the program from 80% to 70% makes three of them fail.

**Limitation.** The LiteSVM version in use cannot load SBPF v3 binaries, so the integration tests run against a v0 build of the same source. The deployed v3 binary is verified by hash, but is not itself executed by these tests.

**Not covered yet:** mints with unsupported extensions, a transfer hook, adversarial `remaining_accounts`, multi-mint scenarios, fuzzing.

---

## Audit readiness

This section is meant for auditors and for grant or subsidy reviewers.

**Scope**

- One Rust file, `programs/taper-protocol/src/lib.rs` — a few hundred lines including comments and unit tests; one instruction.
- Direct dependencies: `anchor-lang`, `anchor-spl` (Token-2022 transfer-fee CPIs), `solana-security-txt`.
- Everything else (the Token-2022 program itself, Anchor, the Solana runtime) is out of scope.

**Areas where a review is most useful**

1. Cross-mint isolation: one PDA is the withdraw authority for every attached mint. Can a hostile mint (transfer hook, permanent delegate, pausable, default-frozen, close authority, confidential extensions) make the PDA's signature do anything beyond the intended burn and transfer, or lock the instruction for other mints?
2. Behavior of Token-2022's harvest CPI with adversarial `remaining_accounts` (duplicates, non-writable, wrong mint, wrong program owner).
3. Vault handling: balance-based distribution, donations to the vault, vault state edge cases (frozen, delegated, closed).
4. Rounding and overflow in the 80/20 split, including the interaction with the fee charged on the reward transfer.
5. Account validation: the vault ATA derivation and the `token_program` address check.
6. Completeness of the mint-requirements list above, and failure modes when a requirement is not met.

**Checks run so far (2026-12-18)**

| Check | Result |
|-------|--------|
| `cargo audit` | 4 advisories (`curve25519-dalek` 4.1.3; `serde_json` 1.0.154, three advisories) and 11 warnings (unmaintained, unsound, yanked crates) in the dependency tree. By our analysis `curve25519-dalek`, `rand` and `libsecp256k1` are not compiled into the on-chain build, and `serde_json` appears only in host-side build tooling. `Cargo.lock` is deliberately frozen to keep the verified hash; dependencies will be revisited in the next release. |
| `cargo clippy` | One cosmetic warning (blank line after a doc comment); intentionally left, see limitations |
| Sec3 X-Ray v0.0.6 (open-source scanner) | "No issues detected"; its IR conversion reported errors on three locations, so its coverage is partial and the result is weak evidence |
| LiteSVM integration tests | 10 tests, listed above; all passing |
| Verified build | Reproduced from a clean clone; verified on-chain |
| Independent audit | **None yet** |

**Source and process**

- Open source; the verified commit is pinned in [Build and verification](#verified-build).
- Security policy: `SECURITY.md` (add it to the repo if it is not there yet). The program embeds `security.txt` (name, project URL, contact, policy, source code, `auditors: None`).
- Change policy: the program upgrade authority is held by the deployer until finalization and then revoked. Anything an audit finds before that moment can be fixed by an upgrade and re-verified.
- Contact for audit coordination: **security@taperprotocol.xyz**.

---

## Repository structure

```text
core/
├── programs/taper-protocol/
│   ├── src/lib.rs             # the program (single instruction)
│   ├── tests/invariants.rs    # LiteSVM integration tests
│   └── Cargo.toml
├── scripts/
│   ├── harvest_taper.js       # harvesting script (devnet / mainnet)
│   └── .env.example           # settings template (copy to .env, never commit .env)
├── Anchor.toml
├── Cargo.toml                 # workspace; pins the Solana version used for verified builds
├── Cargo.lock                 # committed: required for reproducible builds
├── SECURITY.md
└── README.md
```

Add `.env` to `.gitignore`.

---

## Security contact

Please report vulnerabilities privately; do not open a public issue.

- Email: **security@taperprotocol.xyz**
- X: [@taperprotocol](https://x.com/taperprotocol) (for coordination only; do not post details)
- Policy: [`SECURITY.md`](SECURITY.md)
- On-chain: the program's `security.txt` (visible in Solana Explorer and Solscan)

Website: <https://taperprotocol.xyz> · Source: <https://github.com/Taper-protocol/core>
