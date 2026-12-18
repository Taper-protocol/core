//! Integration tests for `harvest_and_distribute`, run against the real compiled program
//! (.so) inside LiteSVM, with the real Token-2022 and Associated Token programs.
//!
//! The program binary is taken from `TAPER_SO` if set, otherwise from
//! `<workspace>/target/deploy/taper_protocol.so`. Build it first, e.g.
//! `solana-verify build --library-name taper_protocol --arch v3` (the verified build).

use base64::Engine;
use litesvm::{types::TransactionResult, LiteSVM};
use solana_instruction::{AccountMeta, Instruction};
use solana_keypair::Keypair;
use solana_message::Message;
use solana_pubkey::Pubkey;
use solana_signer::Signer;
use solana_transaction::Transaction;
use spl_associated_token_account_interface::{
    address::get_associated_token_address_with_program_id,
    instruction::create_associated_token_account,
};
use spl_token_2022_interface::{
    extension::{
        transfer_fee::{
            instruction::{initialize_transfer_fee_config, transfer_checked_with_fee},
            TransferFeeAmount, TransferFeeConfig,
        },
        BaseStateWithExtensions, ExtensionType, StateWithExtensions,
    },
    instruction::{initialize_mint2, mint_to},
    state::{Account as TokenAccount, Mint},
};
use std::str::FromStr;

const PROGRAM_ID: &str = "TaPR2bZ65dndU7m8HC1UZ4vT9Lb3XF7UGnGsmQBMDF6";
// sha256("global:harvest_and_distribute")[..8]
const IX_DISCRIMINATOR: [u8; 8] = [161, 109, 210, 126, 12, 152, 40, 15];
// sha256("event:DistributionEvent")[..8]
const EVENT_DISCRIMINATOR: [u8; 8] = [15, 143, 204, 204, 42, 49, 139, 252];

const DECIMALS: u8 = 9;
const ONE: u64 = 1_000_000_000;
const FEE_BPS: u64 = 5;
const MAX_FEE: u64 = 10_500 * ONE;

fn program_id() -> Pubkey {
    Pubkey::from_str(PROGRAM_ID).unwrap()
}

fn token22() -> Pubkey {
    spl_token_2022_interface::id()
}

/// Token-2022 fee: ceil(amount * bps / 10_000), capped at the maximum fee.
fn fee_of(amount: u64) -> u64 {
    let raw = (amount as u128 * FEE_BPS as u128 + 9_999) / 10_000;
    raw.min(MAX_FEE as u128) as u64
}

fn split(total: u64) -> (u64, u64) {
    let burn = (total as u128 * 80 / 100) as u64;
    (burn, total - burn)
}

#[allow(dead_code)]
struct Fx {
    svm: LiteSVM,
    payer: Keypair, // also the harvest caller
    sender: Keypair,
    receiver: Keypair,
    mint: Keypair,
    pda: Pubkey,
    vault: Pubkey,
    caller_ata: Pubkey,
    sender_ata: Pubkey,
    receiver_ata: Pubkey,
}

fn send(svm: &mut LiteSVM, payer: &Keypair, extra: &[&Keypair], ixs: &[Instruction]) -> TransactionResult {
    svm.expire_blockhash();
    let mut signers: Vec<&Keypair> = vec![payer];
    signers.extend_from_slice(extra);
    let msg = Message::new(ixs, Some(&payer.pubkey()));
    let tx = Transaction::new(&signers, msg, svm.latest_blockhash());
    svm.send_transaction(tx)
}

fn so_path() -> String {
    std::env::var("TAPER_SO").unwrap_or_else(|_| {
        format!("{}/../../target/deploy/taper_protocol.so", env!("CARGO_MANIFEST_DIR"))
    })
}

/// `pda_is_authority = false` creates a mint whose withdraw-withheld authority is NOT the program PDA.
fn setup(pda_is_authority: bool) -> Fx {
    let mut svm = LiteSVM::new();
    let path = so_path();
    assert!(
        std::path::Path::new(&path).exists(),
        "program binary not found at {path}; build it first or set TAPER_SO"
    );
    svm.add_program_from_file(program_id(), &path).unwrap();

    let payer = Keypair::new();
    let sender = Keypair::new();
    let receiver = Keypair::new();
    let mint = Keypair::new();
    svm.airdrop(&payer.pubkey(), 100_000 * ONE).unwrap();

    let (pda, _) = Pubkey::find_program_address(&[b"vault-authority"], &program_id());
    let withdraw_authority = if pda_is_authority { pda } else { Keypair::new().pubkey() };

    // Mint with the TransferFeeConfig extension.
    let space = ExtensionType::try_calculate_account_len::<Mint>(&[ExtensionType::TransferFeeConfig]).unwrap();
    let rent = svm.minimum_balance_for_rent_exemption(space);
    let ixs = [
        solana_system_interface::instruction::create_account(
            &payer.pubkey(), &mint.pubkey(), rent, space as u64, &token22(),
        ),
        initialize_transfer_fee_config(
            &token22(), &mint.pubkey(), Some(&payer.pubkey()), Some(&withdraw_authority), FEE_BPS as u16, MAX_FEE,
        )
        .unwrap(),
        initialize_mint2(&token22(), &mint.pubkey(), &payer.pubkey(), None, DECIMALS).unwrap(),
    ];
    send(&mut svm, &payer, &[&mint], &ixs).unwrap();

    let ata = |w: &Pubkey| get_associated_token_address_with_program_id(w, &mint.pubkey(), &token22());
    let (vault, caller_ata, sender_ata, receiver_ata) =
        (ata(&pda), ata(&payer.pubkey()), ata(&sender.pubkey()), ata(&receiver.pubkey()));

    let mut ixs: Vec<Instruction> = [pda, payer.pubkey(), sender.pubkey(), receiver.pubkey()]
        .iter()
        .map(|w| create_associated_token_account(&payer.pubkey(), w, &mint.pubkey(), &token22()))
        .collect();
    ixs.push(
        mint_to(&token22(), &mint.pubkey(), &sender_ata, &payer.pubkey(), &[], 1_000_000 * ONE).unwrap(),
    );
    send(&mut svm, &payer, &[], &ixs).unwrap();

    Fx { svm, payer, sender, receiver, mint, pda, vault, caller_ata, sender_ata, receiver_ata }
}

impl Fx {
    /// sender -> receiver transfer that withholds the Token-2022 fee on the receiver's account.
    fn transfer(&mut self, amount: u64) {
        let ix = transfer_checked_with_fee(
            &token22(), &self.sender_ata, &self.mint.pubkey(), &self.receiver_ata,
            &self.sender.pubkey(), &[], amount, DECIMALS, fee_of(amount),
        )
        .unwrap();
        send(&mut self.svm, &self.payer, &[&self.sender], &[ix]).unwrap();
    }

    fn harvest_ix(&self, caller_ata: &Pubkey, vault: &Pubkey, token_program: &Pubkey, sources: &[Pubkey]) -> Instruction {
        let mut accounts = vec![
            AccountMeta::new(self.payer.pubkey(), true),
            AccountMeta::new(self.mint.pubkey(), false),
            AccountMeta::new(*vault, false),
            AccountMeta::new_readonly(self.pda, false),
            AccountMeta::new(*caller_ata, false),
            AccountMeta::new_readonly(*token_program, false),
        ];
        accounts.extend(sources.iter().map(|s| AccountMeta::new(*s, false)));
        Instruction { program_id: program_id(), accounts, data: IX_DISCRIMINATOR.to_vec() }
    }

    fn harvest(&mut self, sources: &[Pubkey]) -> TransactionResult {
        let ix = self.harvest_ix(&self.caller_ata.clone(), &self.vault.clone(), &token22(), sources);
        send(&mut self.svm, &self.payer, &[], &[ix])
    }

    fn amount(&self, a: &Pubkey) -> u64 {
        let acc = self.svm.get_account(a).unwrap();
        StateWithExtensions::<TokenAccount>::unpack(&acc.data).unwrap().base.amount
    }

    fn withheld(&self, a: &Pubkey) -> u64 {
        let acc = self.svm.get_account(a).unwrap();
        let st = StateWithExtensions::<TokenAccount>::unpack(&acc.data).unwrap();
        st.get_extension::<TransferFeeAmount>().map(|e| u64::from(e.withheld_amount)).unwrap_or(0)
    }

    fn supply(&self) -> u64 {
        let acc = self.svm.get_account(&self.mint.pubkey()).unwrap();
        StateWithExtensions::<Mint>::unpack(&acc.data).unwrap().base.supply
    }

    fn mint_withheld(&self) -> u64 {
        let acc = self.svm.get_account(&self.mint.pubkey()).unwrap();
        let st = StateWithExtensions::<Mint>::unpack(&acc.data).unwrap();
        u64::from(st.get_extension::<TransferFeeConfig>().unwrap().withheld_amount)
    }
}

/// (mint, total, burned, reward, caller) from the DistributionEvent in the logs.
fn parse_event(logs: &[String]) -> (Pubkey, u64, u64, u64, Pubkey) {
    for l in logs {
        if let Some(b64) = l.strip_prefix("Program data: ") {
            let raw = base64::engine::general_purpose::STANDARD.decode(b64).unwrap();
            if raw.len() == 8 + 32 + 8 * 3 + 32 && raw[..8] == EVENT_DISCRIMINATOR {
                let u = |i: usize| u64::from_le_bytes(raw[i..i + 8].try_into().unwrap());
                let pk = |i: usize| Pubkey::try_from(&raw[i..i + 32]).unwrap();
                return (pk(8), u(40), u(48), u(56), pk(64));
            }
        }
    }
    panic!("DistributionEvent not found in logs");
}

fn logs_of(r: &TransactionResult) -> String {
    match r {
        Ok(m) => m.logs.join("\n"),
        Err(e) => e.meta.logs.join("\n"),
    }
}

#[test]
fn happy_path_splits_80_20_and_empties_vault() {
    let mut fx = setup(true);
    fx.transfer(1_000 * ONE);
    let total = fee_of(1_000 * ONE); // 0.5 TAPR withheld on the receiver
    assert_eq!(fx.withheld(&fx.receiver_ata), total);

    let supply_before = fx.supply();
    let sources = [fx.receiver_ata];
    let res = fx.harvest(&sources);
    assert!(res.is_ok(), "harvest failed:\n{}", logs_of(&res));

    let (burn, reward) = split(total);
    assert_eq!(burn, 400_000_000);
    assert_eq!(reward, 100_000_000);

    // Event content.
    let (mint, e_total, e_burn, e_reward, e_caller) = parse_event(&res.unwrap().logs);
    assert_eq!(mint, fx.mint.pubkey());
    assert_eq!((e_total, e_burn, e_reward), (total, burn, reward));
    assert_eq!(e_caller, fx.payer.pubkey());

    // Balances.
    assert_eq!(fx.supply(), supply_before - burn, "supply must drop by exactly the burned amount");
    assert_eq!(fx.amount(&fx.vault), 0, "vault must be empty after distribution");
    assert_eq!(fx.withheld(&fx.receiver_ata), 0);
    assert_eq!(fx.mint_withheld(), 0);
    // The reward transfer itself pays the transfer fee, which stays withheld on the caller account.
    assert_eq!(fx.amount(&fx.caller_ata), reward - fee_of(reward));
    assert_eq!(fx.withheld(&fx.caller_ata), fee_of(reward));
}

#[test]
fn conservation_for_many_amounts() {
    for amount in [1u64, 3, 1_999, 123_456_789, 5_000_000_000_000, 900_000 * ONE] {
        let mut fx = setup(true);
        fx.transfer(amount);
        let total = fee_of(amount);
        let supply_before = fx.supply();
        let sources = [fx.receiver_ata];
        let res = fx.harvest(&sources);
        assert!(res.is_ok(), "amount {amount}: {}", logs_of(&res));
        let (burn, reward) = split(total);
        assert_eq!(fx.supply(), supply_before - burn, "amount {amount}");
        assert_eq!(fx.amount(&fx.vault), 0, "amount {amount}");
        assert_eq!(
            fx.amount(&fx.caller_ata) + fx.withheld(&fx.caller_ata),
            reward,
            "amount {amount}: reward must equal what the caller holds plus the fee on the reward transfer"
        );
    }
}

#[test]
fn second_call_with_same_sources_has_nothing_to_distribute() {
    let mut fx = setup(true);
    fx.transfer(1_000 * ONE);
    let sources = [fx.receiver_ata];
    assert!(fx.harvest(&sources).is_ok());
    let r = fx.harvest(&sources);
    assert!(r.is_err());
    assert!(logs_of(&r).contains("NothingToDistribute"), "{}", logs_of(&r));
}

#[test]
fn fee_withheld_on_reward_is_collected_by_next_harvest() {
    let mut fx = setup(true);
    fx.transfer(1_000 * ONE);
    let sources = [fx.receiver_ata];
    assert!(fx.harvest(&sources).is_ok());
    let leftover = fx.withheld(&fx.caller_ata);
    assert!(leftover > 0);

    let supply_before = fx.supply();
    let sources = [fx.caller_ata];
    let res = fx.harvest(&sources);
    assert!(res.is_ok(), "{}", logs_of(&res));
    assert_eq!(fx.supply(), supply_before - split(leftover).0);
    assert_eq!(fx.amount(&fx.vault), 0);
}

#[test]
fn rejects_empty_remaining_accounts() {
    let mut fx = setup(true);
    fx.transfer(1_000 * ONE);
    let r = fx.harvest(&[]);
    assert!(r.is_err());
    assert!(logs_of(&r).contains("NoAccountsToHarvest"), "{}", logs_of(&r));
}

#[test]
fn nothing_collected_means_error_and_no_state_change() {
    let mut fx = setup(true);
    let supply_before = fx.supply();
    let sources = [fx.receiver_ata]; // no fees withheld anywhere
    let r = fx.harvest(&sources);
    assert!(r.is_err());
    assert!(logs_of(&r).contains("NothingToDistribute"), "{}", logs_of(&r));
    assert_eq!(fx.supply(), supply_before);
}

#[test]
fn rejects_legacy_token_program() {
    let mut fx = setup(true);
    fx.transfer(1_000 * ONE);
    let legacy = Pubkey::from_str("TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA").unwrap();
    let ix = fx.harvest_ix(&fx.caller_ata.clone(), &fx.vault.clone(), &legacy, &[fx.receiver_ata]);
    let r = send(&mut fx.svm, &fx.payer, &[], &[ix]);
    assert!(r.is_err());
    assert_eq!(fx.withheld(&fx.receiver_ata), fee_of(1_000 * ONE), "state must be untouched");
}

#[test]
fn rejects_vault_that_is_not_the_pda_ata() {
    let mut fx = setup(true);
    fx.transfer(1_000 * ONE);
    // Try to point the "vault" at the caller's own account so the whole fee would land there.
    let ix = fx.harvest_ix(&fx.caller_ata.clone(), &fx.caller_ata.clone(), &token22(), &[fx.receiver_ata]);
    let r = send(&mut fx.svm, &fx.payer, &[], &[ix]);
    assert!(r.is_err());
    assert_eq!(fx.amount(&fx.caller_ata), 0);
    assert_eq!(fx.withheld(&fx.receiver_ata), fee_of(1_000 * ONE));
}

#[test]
fn rejects_caller_token_account_owned_by_someone_else() {
    let mut fx = setup(true);
    fx.transfer(1_000 * ONE);
    let ix = fx.harvest_ix(&fx.sender_ata.clone(), &fx.vault.clone(), &token22(), &[fx.receiver_ata]);
    let before = fx.amount(&fx.sender_ata);
    let r = send(&mut fx.svm, &fx.payer, &[], &[ix]);
    assert!(r.is_err());
    assert_eq!(fx.amount(&fx.sender_ata), before);
}

#[test]
fn mint_without_pda_authority_fails_atomically() {
    let mut fx = setup(false);
    fx.transfer(1_000 * ONE);
    let supply_before = fx.supply();
    let r = fx.harvest(&[fx.receiver_ata]);
    assert!(r.is_err(), "harvest must fail when the PDA is not the withdraw authority");
    assert_eq!(fx.supply(), supply_before);
    assert_eq!(fx.amount(&fx.vault), 0);
    assert_eq!(fx.amount(&fx.caller_ata), 0);
    // The failed transaction rolled back, so the fee is still withheld on the receiver.
    assert_eq!(fx.withheld(&fx.receiver_ata), fee_of(1_000 * ONE));
}
