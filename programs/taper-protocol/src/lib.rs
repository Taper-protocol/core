use anchor_lang::prelude::*;

use anchor_spl::token_2022_extensions::transfer_fee::{
    harvest_withheld_tokens_to_mint,
    withdraw_withheld_tokens_from_mint,
    HarvestWithheldTokensToMint,
    WithdrawWithheldTokensFromMint,
};

use anchor_spl::token_interface::{
    burn,
    transfer_checked,
    Burn,
    Mint,
    TokenAccount,
    TokenInterface,
    TransferChecked,
};

declare_id!("TaPR2bZ65dndU7m8HC1UZ4vT9Lb3XF7UGnGsmQBMDF6");

#[cfg(not(feature = "no-entrypoint"))]
solana_security_txt::security_txt! {
    name: "Taper Protocol",
    project_url: "https://taperprotocol.xyz",
    contacts: "email:security@taperprotocol.xyz ,twitter:@taperprotocol",
    policy: "https://github.com/Taper-protocol/core/blob/main/SECURITY.md",
    preferred_languages: "en,ru",
    source_code: "https://github.com/Taper-protocol/core",
    auditors: "None"
}

// ============================================================
// CONSTANTS
// ============================================================

// Seed of the Vault authority PDA
pub const VAULT_AUTHORITY_SEED: &[u8] = b"vault-authority";

// Distribution shares:
// 80% burned
// 20% paid to the caller
const BURN_PERCENT: u128 = 80;
const PERCENT_DENOMINATOR: u128 = 100;

// ============================================================
// DISTRIBUTION MATH
// ============================================================

/// Splits `total` into (burn, caller).
///
/// Intermediate calculations use u128 to prevent overflow.
///
/// Rounding remainder goes to the caller.
///
/// The two shares always sum to `total`.
pub fn split_amount(total: u64) -> Result<(u64, u64)> {
    let burn_amount = u64::try_from(
        (total as u128) * BURN_PERCENT / PERCENT_DENOMINATOR
    )
    .map_err(|_| error!(ErrorCode::MathOverflow))?;

    let caller_amount = total
        .checked_sub(burn_amount)
        .ok_or(ErrorCode::MathOverflow)?;

    Ok((burn_amount, caller_amount))
}

// ============================================================
// TAPER PROTOCOL
// ============================================================

#[program]
pub mod taper_protocol {
    use super::*;

    /// Permissionless fee harvesting and distribution.
    ///
    /// Supports compatible Token-2022 mints whose
    /// withdraw-withheld authority is this program's PDA.
    ///
    /// Distribution:
    /// 80% burn
    /// 20% caller reward

    pub fn harvest_and_distribute<'info>(
        ctx: Context<'info, HarvestAndDistribute<'info>>,
    ) -> Result<()> {

        require!(
            !ctx.remaining_accounts.is_empty(),
            ErrorCode::NoAccountsToHarvest
        );

        // ----------------------------------------------------
        // TOKEN PROGRAM
        // ----------------------------------------------------

        let token_program_key = ctx.accounts.token_program.key();

        // ----------------------------------------------------
        // PDA SIGNER SEEDS
        // ----------------------------------------------------

        let bump = ctx.bumps.vault_authority;

        let signer_seeds: &[&[&[u8]]] = &[
            &[
                VAULT_AUTHORITY_SEED,
                &[bump],
            ],
        ];

        // ----------------------------------------------------
        // STEP 1: HARVEST WITHHELD FEES
        // ----------------------------------------------------

        harvest_withheld_tokens_to_mint(
            CpiContext::new(
                token_program_key,
                HarvestWithheldTokensToMint {
                    token_program_id: ctx
                        .accounts
                        .token_program
                        .to_account_info(),

                    mint: ctx
                        .accounts
                        .mint
                        .to_account_info(),
                },
            ),
            ctx.remaining_accounts.to_vec(),
        )?;

        // ----------------------------------------------------
        // STEP 2: WITHDRAW FEES TO VAULT
        // ----------------------------------------------------

        withdraw_withheld_tokens_from_mint(
            CpiContext::new(
                token_program_key,
                WithdrawWithheldTokensFromMint {
                    token_program_id: ctx
                        .accounts
                        .token_program
                        .to_account_info(),

                    mint: ctx
                        .accounts
                        .mint
                        .to_account_info(),

                    destination: ctx
                        .accounts
                        .vault
                        .to_account_info(),

                    authority: ctx
                        .accounts
                        .vault_authority
                        .to_account_info(),
                },
            )
            .with_signer(signer_seeds),
        )?;

        // ----------------------------------------------------
        // STEP 3: RELOAD VAULT BALANCE
        // ----------------------------------------------------

        ctx.accounts.vault.reload()?;

        let total = ctx.accounts.vault.amount;

        require!(
            total > 0,
            ErrorCode::NothingToDistribute
        );

        // ----------------------------------------------------
        // STEP 4: CALCULATE DISTRIBUTION
        // ----------------------------------------------------

        let (burn_amount, caller_amount) = split_amount(total)?;

        // ----------------------------------------------------
        // STEP 5: BURN 80%
        // ----------------------------------------------------

        burn(
            CpiContext::new(
                token_program_key,
                Burn {
                    mint: ctx
                        .accounts
                        .mint
                        .to_account_info(),

                    from: ctx
                        .accounts
                        .vault
                        .to_account_info(),

                    authority: ctx
                        .accounts
                        .vault_authority
                        .to_account_info(),
                },
            )
            .with_signer(signer_seeds),

            burn_amount,
        )?;

        // ----------------------------------------------------
        // STEP 6: PAY 20% TO CALLER
        // ----------------------------------------------------

        transfer_checked(
            CpiContext::new(
                token_program_key,
                TransferChecked {
                    from: ctx
                        .accounts
                        .vault
                        .to_account_info(),

                    mint: ctx
                        .accounts
                        .mint
                        .to_account_info(),

                    to: ctx
                        .accounts
                        .caller_token_account
                        .to_account_info(),

                    authority: ctx
                        .accounts
                        .vault_authority
                        .to_account_info(),
                },
            )
            .with_signer(signer_seeds),

            caller_amount,

            ctx.accounts.mint.decimals,
        )?;

        // ----------------------------------------------------
        // STEP 7: EMIT DISTRIBUTION EVENT
        // ----------------------------------------------------

        emit!(DistributionEvent {

            // NEW: Mint address for indexers
            mint: ctx.accounts.mint.key(),

            total_collected: total,

            burned: burn_amount,

            caller_reward: caller_amount,

            caller: ctx.accounts.caller.key(),
        });

        Ok(())
    }
}

// ============================================================
// ACCOUNTS
// ============================================================

#[derive(Accounts)]
pub struct HarvestAndDistribute<'info> {

    #[account(mut)]
    pub caller: Signer<'info>,

    #[account(mut)]
    pub mint: InterfaceAccount<'info, Mint>,

    /// Canonical ATA of the vault authority PDA.
    ///
    /// Must be created before harvesting.

    #[account(
        mut,
        associated_token::mint = mint,
        associated_token::authority = vault_authority,
        associated_token::token_program = token_program,
    )]
    pub vault: InterfaceAccount<'info, TokenAccount>,

    /// CHECK:
    /// PDA validated through seeds and bump.

    #[account(
        seeds = [VAULT_AUTHORITY_SEED],
        bump
    )]
    pub vault_authority: UncheckedAccount<'info>,

    /// Caller receives the harvesting reward.

    #[account(
        mut,
        token::mint = mint,
        token::authority = caller.key(),
    )]
    pub caller_token_account: InterfaceAccount<'info, TokenAccount>,

    /// Only Token-2022 is accepted.

    #[account(
        address = anchor_spl::token_2022::ID
    )]
    pub token_program: Interface<'info, TokenInterface>,
}

// ============================================================
// EVENTS
// ============================================================

#[event]
pub struct DistributionEvent {

    /// Token-2022 mint address.
    ///
    /// Allows indexers to track multiple tokens
    /// using the same Taper Protocol program.
    pub mint: Pubkey,

    /// Total tokens available for distribution.
    pub total_collected: u64,

    /// Tokens permanently burned.
    pub burned: u64,

    /// Tokens allocated to the caller.
    pub caller_reward: u64,

    /// Address that triggered harvesting.
    pub caller: Pubkey,
}

// ============================================================
// ERRORS
// ============================================================

#[error_code]
pub enum ErrorCode {

    #[msg("No accounts were provided to harvest fees from.")]
    NoAccountsToHarvest,

    #[msg("The Vault has no tokens available for distribution.")]
    NothingToDistribute,

    #[msg("Math overflow while computing shares.")]
    MathOverflow,
}

// ============================================================
// TESTS
// ============================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_sums_to_total() {

        for total in [
            1u64,
            9,
            10,
            99,
            100,
            101,
            1_000_003,
            u64::MAX / 2,
            u64::MAX,
        ] {

            let (burned, caller) = split_amount(total).unwrap();

            assert_eq!(
                burned as u128 + caller as u128,
                total as u128
            );
        }
    }

    #[test]
    fn split_exact_values() {

        assert_eq!(
            split_amount(100).unwrap(),
            (80, 20)
        );

        assert_eq!(
            split_amount(1).unwrap(),
            (0, 1)
        );

        assert_eq!(
            split_amount(10).unwrap(),
            (8, 2)
        );
    }

    #[test]
    fn split_does_not_overflow_on_max() {

        let (burned, caller) =
            split_amount(u64::MAX).unwrap();

        assert!(burned > caller && caller > 0);
    }
}