// harvest_taper.js v2 — Taper Protocol: сбор комиссий и распределение (devnet / mainnet)
//
// Запуск:
//   node harvest_taper.js --dry     только проверки и симуляция, ничего не отправляется
//   node harvest_taper.js           найти счета с удержанной комиссией и вызвать harvest_and_distribute
//   node harvest_taper.js --yes     то же без вопроса подтверждения (для mainnet подтверждение обязательно иначе)
//
// Настройки берутся из файла .env рядом со скриптом (или из ENV_FILE=путь) и из переменных окружения.
// Переменные окружения, заданные в терминале, важнее значений из .env.
//
// Переменные:
//   CLUSTER       devnet (по умолчанию) или mainnet-beta
//   RPC_URL       свой RPC (для mainnet настоятельно рекомендуется, например Helius)
//   MINT          адрес минта; по умолчанию TAPR выбранной сети
//   WALLET_PATH   ключ кошелька (caller). По умолчанию ~/.config/solana/solflare-wallet.json
//   PRIORITY_FEE  цена compute unit в micro-lamports (по умолчанию 5000 на mainnet, 0 на devnet)
//   MIN_REWARD    не отправлять, если ожидаемая награда меньше этого значения (в токенах, например 0.5)
//   EXTRA_SOURCES токен-аккаунты через запятую для дополнительной проверки
//
// Зависимости: npm install @solana/web3.js@1 @solana/spl-token
// IDL и Anchor не нужны: инструкция и событие собираются вручную по известным значениям.
//
// Распределение в контракте: 80% сжигается, 20% идёт вызывающему (caller).

const fs = require("fs");
const path = require("path");
const os = require("os");
const readline = require("readline");
const {
  Connection,
  Keypair,
  PublicKey,
  Transaction,
  TransactionInstruction,
  ComputeBudgetProgram,
  clusterApiUrl,
  sendAndConfirmTransaction,
  LAMPORTS_PER_SOL,
} = require("@solana/web3.js");
const {
  getAssociatedTokenAddressSync,
  createAssociatedTokenAccountIdempotentInstruction,
  getMint,
  getAccount,
  unpackAccount,
  getTransferFeeAmount,
  getTransferFeeConfig,
  TOKEN_2022_PROGRAM_ID,
} = require("@solana/spl-token");

// ---- Загрузка .env (без внешних пакетов) -----------------------------------

/** Читает .env: KEY=value, комментарии #, кавычки, префикс export. Уже заданные переменные не перезаписываются. */
function loadEnvFile() {
  const file = process.env.ENV_FILE || path.join(__dirname, ".env");
  if (!fs.existsSync(file)) return null;
  for (const raw of fs.readFileSync(file, "utf8").split(/\r?\n/)) {
    const text = raw.trim();
    if (!text || text.startsWith("#")) continue;
    const m = /^(?:export\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*=\s*(.*)$/.exec(text);
    if (!m) continue;
    let value = m[2].trim();
    const quoted = /^(["'])(.*?)\1\s*(?:#.*)?$/.exec(value);
    value = quoted ? quoted[2] : value.replace(/\s+#.*$/, "");
    if (value === "") continue; // пустое значение = не задано
    if (process.env[m[1]] === undefined) process.env[m[1]] = value;
  }
  return file;
}

function expandHome(p) {
  return p === "~" ? os.homedir() : p.startsWith("~/") ? path.join(os.homedir(), p.slice(2)) : p;
}

// ---- Константы ------------------------------------------------------------

const PROGRAM_ID = new PublicKey("TaPR2bZ65dndU7m8HC1UZ4vT9Lb3XF7UGnGsmQBMDF6");
const VAULT_AUTHORITY_SEED = Buffer.from("vault-authority");

// sha256("global:harvest_and_distribute")[..8] и sha256("event:DistributionEvent")[..8]
const IX_DISCRIMINATOR = Buffer.from([161, 109, 210, 126, 12, 152, 40, 15]);
const EVENT_DISCRIMINATOR = Buffer.from([15, 143, 204, 204, 42, 49, 139, 252]);

const NETWORKS = {
  devnet: {
    genesis: "EtWTRABZaYq6iMfeYKouRu166VU2xqa1wcaWoxPkrZBG",
    mint: "91eMb4xUjXLRpCw5TMM7HwaCaju3c7KEs25B96KpUbCQ",
    priorityFee: 0,
  },
  "mainnet-beta": {
    genesis: "5eykt4UsFv8P8NJdTREpY1vzqKqZKvdpKuc147dw2N9d",
    mint: "DnJWzZBpcpjwqut4JmGWERCR8CKeK5iNba9WJinwTAPR",
    priorityFee: 5000,
  },
};

const MAX_SOURCES_PER_TX = 20;
const BASE_CU_LIMIT = 400_000;

// ---- Вспомогательные функции ---------------------------------------------

function fmt(raw, decimals) {
  const neg = raw < 0n;
  const v = neg ? -raw : raw;
  const base = 10n ** BigInt(decimals);
  const whole = (v / base).toString().replace(/\B(?=(\d{3})+(?!\d))/g, " ");
  const frac = decimals ? (v % base).toString().padStart(decimals, "0").replace(/0+$/, "") : "";
  return (neg ? "-" : "") + whole + (frac ? "," + frac : "");
}

function pct(part, total) {
  if (total === 0n) return "0%";
  return (Number((part * 1000000n) / total) / 10000).toFixed(2).replace(".", ",") + "%";
}

function short(pk) {
  const s = pk.toString();
  return s.slice(0, 4) + "…" + s.slice(-4);
}

function line(title = "") {
  console.log("\n" + "─".repeat(8) + (title ? " " + title + " " : "") + "─".repeat(Math.max(4, 54 - title.length)));
}

/** Токены ("0.5") -> raw BigInt с учётом decimals. */
function parseTokens(str, decimals) {
  const m = /^(\d+)(?:\.(\d+))?$/.exec(String(str).trim());
  if (!m) throw new Error(`Не удалось разобрать число: ${str}`);
  const frac = (m[2] || "").padEnd(decimals, "0").slice(0, decimals);
  return BigInt(m[1]) * 10n ** BigInt(decimals) + BigInt(frac || "0");
}

/** Те же формулы, что в контракте: burn = total*80/100, остаток вызывающему. */
function splitAmount(total) {
  const burn = (total * 80n) / 100n;
  return { burn, reward: total - burn };
}

/** Разбор DistributionEvent: disc(8) mint(32) total(8) burned(8) reward(8) caller(32). */
function decodeDistributionEvent(base64Data) {
  const raw = Buffer.from(base64Data, "base64");
  if (raw.length !== 8 + 32 + 24 + 32) return null;
  if (!raw.subarray(0, 8).equals(EVENT_DISCRIMINATOR)) return null;
  return {
    mint: new PublicKey(raw.subarray(8, 40)),
    total: raw.readBigUInt64LE(40),
    burned: raw.readBigUInt64LE(48),
    reward: raw.readBigUInt64LE(56),
    caller: new PublicKey(raw.subarray(64, 96)),
  };
}

function findEvent(logs, mint) {
  for (const l of logs || []) {
    const prefix = "Program data: ";
    if (!l.startsWith(prefix)) continue;
    const ev = decodeDistributionEvent(l.slice(prefix.length));
    if (ev && ev.mint.equals(mint)) return ev;
  }
  return null;
}

function buildHarvestIx({ caller, mint, vault, vaultAuthority, callerAta, sources }) {
  const keys = [
    { pubkey: caller, isSigner: true, isWritable: true },
    { pubkey: mint, isSigner: false, isWritable: true },
    { pubkey: vault, isSigner: false, isWritable: true },
    { pubkey: vaultAuthority, isSigner: false, isWritable: false },
    { pubkey: callerAta, isSigner: false, isWritable: true },
    { pubkey: TOKEN_2022_PROGRAM_ID, isSigner: false, isWritable: false },
    ...sources.map((pubkey) => ({ pubkey, isSigner: false, isWritable: true })),
  ];
  return new TransactionInstruction({ programId: PROGRAM_ID, keys, data: IX_DISCRIMINATOR });
}

function ask(question) {
  const rl = readline.createInterface({ input: process.stdin, output: process.stdout });
  return new Promise((resolve) => rl.question(question, (a) => { rl.close(); resolve(a.trim()); }));
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// ---- Поиск счетов с удержанной комиссией ---------------------------------

async function listCandidateAccounts(connection, mint, known, extra) {
  try {
    const accounts = await connection.getProgramAccounts(TOKEN_2022_PROGRAM_ID, {
      commitment: "confirmed",
      filters: [{ memcmp: { offset: 0, bytes: mint.toBase58() } }],
    });
    console.log(`Режим поиска: getProgramAccounts (найдено аккаунтов: ${accounts.length})`);
    return accounts;
  } catch {
    console.log("⚠ RPC не отдаёт getProgramAccounts для Token-2022. Проверяю топ-20 держателей, EXTRA_SOURCES и свои счета.");
    console.log("  Часть счетов с комиссией может быть пропущена. Для полного списка используйте RPC с поддержкой метода (Helius).");
  }

  const keys = new Map();
  try {
    const largest = await connection.getTokenLargestAccounts(mint, "confirmed");
    for (const { address } of largest.value) keys.set(address.toBase58(), address);
  } catch (e) {
    console.log("getTokenLargestAccounts недоступен:", e.message);
  }
  for (const a of extra) keys.set(a.toBase58(), a);
  for (const k of known) keys.set(k.toBase58(), k);

  const list = [...keys.values()];
  const result = [];
  for (let i = 0; i < list.length; i += 100) {
    const batch = list.slice(i, i + 100);
    const infos = await connection.getMultipleAccountsInfo(batch, "confirmed");
    infos.forEach((info, j) => {
      if (info && info.owner.equals(TOKEN_2022_PROGRAM_ID)) result.push({ pubkey: batch[j], account: info });
    });
  }
  console.log(`Режим поиска: запасной (проверено токен-аккаунтов: ${result.length})`);
  return result;
}

async function findFeeSources(connection, mint, known, extra) {
  const sources = [];
  for (const { pubkey, account } of await listCandidateAccounts(connection, mint, known, extra)) {
    let parsed;
    try {
      parsed = unpackAccount(pubkey, account, TOKEN_2022_PROGRAM_ID);
    } catch {
      continue;
    }
    if (!parsed.mint.equals(mint)) continue;
    const ext = getTransferFeeAmount(parsed);
    const withheld = ext ? BigInt(ext.withheldAmount.toString()) : 0n;
    if (withheld > 0n) sources.push({ pubkey, owner: parsed.owner, balance: parsed.amount, withheld });
  }
  sources.sort((x, y) => (x.withheld < y.withheld ? 1 : x.withheld > y.withheld ? -1 : 0));
  return sources;
}

async function balanceOrZero(connection, address) {
  const info = await connection.getAccountInfo(address, "confirmed");
  if (!info) return 0n;
  return (await getAccount(connection, address, "confirmed", TOKEN_2022_PROGRAM_ID)).amount;
}

// ---- Основная логика -------------------------------------------------------

async function main() {
  const envFile = loadEnvFile();
  if (envFile) {
    console.log(`Настройки из файла: ${envFile}`);
    if (process.platform !== "win32" && (fs.statSync(envFile).mode & 0o077) !== 0) {
      console.log(`⚠ Файл ${envFile} доступен другим пользователям. Выполните: chmod 600 "${envFile}"`);
    }
  }
  const DRY_RUN = process.argv.includes("--dry");
  const ASSUME_YES = process.argv.includes("--yes");

  const CLUSTER = process.env.CLUSTER || "devnet";
  const net = NETWORKS[CLUSTER];
  if (!net) throw new Error("CLUSTER должен быть devnet или mainnet-beta");
  const isMainnet = CLUSTER === "mainnet-beta";

  const MINT = new PublicKey(process.env.MINT || net.mint);
  const RPC_URL = process.env.RPC_URL || clusterApiUrl(CLUSTER);
  const WALLET_PATH = expandHome(process.env.WALLET_PATH || "~/.config/solana/solflare-wallet.json");
  const PRIORITY_FEE = process.env.PRIORITY_FEE !== undefined ? Number(process.env.PRIORITY_FEE) : net.priorityFee;
  if (!Number.isFinite(PRIORITY_FEE) || PRIORITY_FEE < 0) throw new Error("PRIORITY_FEE должен быть числом >= 0");
  const EXTRA_SOURCES = (process.env.EXTRA_SOURCES || "")
    .split(",").map((x) => x.trim()).filter(Boolean).map((x) => new PublicKey(x));

  const connection = new Connection(RPC_URL, "confirmed");
  const caller = Keypair.fromSecretKey(Uint8Array.from(JSON.parse(fs.readFileSync(WALLET_PATH, "utf8"))));
  const [VAULT_AUTHORITY] = PublicKey.findProgramAddressSync([VAULT_AUTHORITY_SEED], PROGRAM_ID);

  // 1. Защита от запуска не в той сети
  const genesis = await connection.getGenesisHash();
  if (genesis !== net.genesis) {
    throw new Error(`RPC относится к другой сети: genesis ${genesis}, ожидался ${net.genesis} (${CLUSTER}).`);
  }
  if (isMainnet && !process.env.RPC_URL) {
    console.log("⚠ RPC_URL не задан: используется публичный RPC, он часто отказывает. Задайте свой (Helius и т.п.).");
  }

  // 2. Программа и минт
  const programInfo = await connection.getAccountInfo(PROGRAM_ID, "confirmed");
  if (!programInfo || !programInfo.executable) throw new Error(`Программа ${PROGRAM_ID.toBase58()} не найдена в ${CLUSTER}.`);

  const mintInfo = await getMint(connection, MINT, "confirmed", TOKEN_2022_PROGRAM_ID);
  const D = mintInfo.decimals;
  const feeCfg = getTransferFeeConfig(mintInfo);
  if (!feeCfg) throw new Error("У минта нет расширения Transfer Fee.");
  if (!feeCfg.withdrawWithheldAuthority || !feeCfg.withdrawWithheldAuthority.equals(VAULT_AUTHORITY)) {
    throw new Error(`Withdraw-withheld authority минта (${feeCfg.withdrawWithheldAuthority?.toBase58()}) не равен PDA программы ${VAULT_AUTHORITY.toBase58()}.`);
  }

  const callerAta = getAssociatedTokenAddressSync(MINT, caller.publicKey, false, TOKEN_2022_PROGRAM_ID);
  const vault = getAssociatedTokenAddressSync(MINT, VAULT_AUTHORITY, true, TOKEN_2022_PROGRAM_ID);

  line("TAPR harvest");
  console.log("Сеть:              ", CLUSTER);
  console.log("RPC:               ", RPC_URL.replace(/(api[-_]?key=)[^&]+/i, "$1***"));
  console.log("Программа:         ", PROGRAM_ID.toBase58());
  console.log("Минт:              ", MINT.toBase58());
  console.log("PDA:               ", VAULT_AUTHORITY.toBase58());
  console.log("Кошелёк (caller):  ", caller.publicKey.toBase58());
  console.log("ATA caller:        ", callerAta.toBase58());
  console.log("Хранилище (vault): ", vault.toBase58());
  const sol = await connection.getBalance(caller.publicKey, "confirmed");
  console.log("Баланс SOL:        ", (sol / LAMPORTS_PER_SOL).toFixed(4));

  // 3. Поиск комиссии
  line("Поиск накопленной комиссии");
  const sources = await findFeeSources(connection, MINT, [callerAta, vault], EXTRA_SOURCES);
  const totalWithheld = sources.reduce((s, x) => s + x.withheld, 0n);
  sources.forEach((s, i) => {
    console.log(
      `${String(i + 1).padStart(2)}. ${s.pubkey.toBase58()}  (владелец ${short(s.owner)})` +
        `\n    баланс: ${fmt(s.balance, D)}   удержано: ${fmt(s.withheld, D)} TAPR`
    );
  });
  const onMint = BigInt(feeCfg.withheldAmount.toString());
  const vaultBefore = await balanceOrZero(connection, vault);
  const callerBefore = await balanceOrZero(connection, callerAta);
  const supplyBefore = mintInfo.supply;

  const expectedTotal = totalWithheld + onMint + vaultBefore;
  const expected = splitAmount(expectedTotal);
  console.log(`Удержано на ${sources.length} счетах: ${fmt(totalWithheld, D)} TAPR`);
  console.log(`Уже на минте:        ${fmt(onMint, D)} TAPR`);
  console.log(`В хранилище:         ${fmt(vaultBefore, D)} TAPR`);
  console.log(`Ожидается к сбору:   ${fmt(expectedTotal, D)} TAPR  (сжечь ${fmt(expected.burn, D)}, награда ${fmt(expected.reward, D)})`);
  console.log(`Supply до вызова:    ${fmt(supplyBefore, D)} TAPR`);

  if (expectedTotal === 0n) {
    console.log("\nСобирать нечего. Сделайте переводы токена и запустите снова.");
    return;
  }
  if (process.env.MIN_REWARD !== undefined) {
    const min = parseTokens(process.env.MIN_REWARD, D);
    if (expected.reward < min) {
      console.log(`\nОжидаемая награда ${fmt(expected.reward, D)} меньше MIN_REWARD ${fmt(min, D)}. Пропускаю.`);
      return;
    }
  }

  // 4. Порции по MAX_SOURCES_PER_TX. Без источников передаём vault (программа требует непустой список).
  const list = sources.length ? sources.map((s) => s.pubkey) : [vault];
  const chunks = [];
  for (let i = 0; i < list.length; i += MAX_SOURCES_PER_TX) chunks.push(list.slice(i, i + MAX_SOURCES_PER_TX));

  const makeTx = (chunk, cuLimit) => {
    const tx = new Transaction();
    tx.add(ComputeBudgetProgram.setComputeUnitLimit({ units: cuLimit }));
    if (PRIORITY_FEE > 0) tx.add(ComputeBudgetProgram.setComputeUnitPrice({ microLamports: PRIORITY_FEE }));
    tx.add(createAssociatedTokenAccountIdempotentInstruction(caller.publicKey, vault, VAULT_AUTHORITY, MINT, TOKEN_2022_PROGRAM_ID));
    tx.add(createAssociatedTokenAccountIdempotentInstruction(caller.publicKey, callerAta, caller.publicKey, MINT, TOKEN_2022_PROGRAM_ID));
    tx.add(buildHarvestIx({ caller: caller.publicKey, mint: MINT, vault, vaultAuthority: VAULT_AUTHORITY, callerAta, sources: chunk }));
    return tx;
  };

  // 5. Симуляция первой порции: ошибки видны до оплаты комиссии
  line("Симуляция");
  const simTx = makeTx(chunks[0], BASE_CU_LIMIT);
  simTx.feePayer = caller.publicKey;
  simTx.recentBlockhash = (await connection.getLatestBlockhash("confirmed")).blockhash;
  const sim = await connection.simulateTransaction(simTx, [caller]);
  if (sim.value.err) {
    console.error("Симуляция не прошла:", JSON.stringify(sim.value.err));
    console.error((sim.value.logs || []).join("\n"));
    process.exitCode = 1;
    return;
  }
  const used = sim.value.unitsConsumed || BASE_CU_LIMIT;
  const cuLimit = Math.min(1_400_000, Math.ceil(used * 1.25) + 5_000);
  const feeEstimate = 5000 + Math.ceil((PRIORITY_FEE * cuLimit) / 1_000_000);
  console.log(`Симуляция успешна. Compute units: ${used}, лимит: ${cuLimit}, комиссия сети ≈ ${(feeEstimate / LAMPORTS_PER_SOL).toFixed(6)} SOL на вызов.`);
  console.log(`Вызовов: ${chunks.length} (счетов в первом: ${chunks[0].length}).`);

  if (DRY_RUN) {
    console.log("\n--dry: ничего не отправлено.");
    return;
  }

  // 6. Подтверждение
  if (isMainnet && !ASSUME_YES) {
    const answer = await ask(`\nОтправить ${chunks.length} транзакцию(и) в MAINNET? Введите "yes": `);
    if (answer !== "yes") {
      console.log("Отменено.");
      return;
    }
  }

  // 7. Отправка
  const totals = { collected: 0n, burned: 0n, reward: 0n };
  let missingEvents = 0;
  for (let i = 0; i < chunks.length; i++) {
    line(`Вызов ${i + 1} из ${chunks.length} (${chunks[i].length} счетов)`);
    let sig;
    try {
      sig = await sendAndConfirmTransaction(connection, makeTx(chunks[i], cuLimit), [caller], {
        commitment: "confirmed",
        maxRetries: 5,
      });
    } catch (err) {
      console.error("Ошибка вызова:", err.message || err);
      if (err.logs) console.error(err.logs.join("\n"));
      process.exitCode = 1;
      return;
    }
    const suffix = isMainnet ? "" : `?cluster=${CLUSTER}`;
    console.log("Транзакция:", sig);
    console.log("Explorer:  ", `https://explorer.solana.com/tx/${sig}${suffix}`);

    let ev = null;
    for (let attempt = 0; attempt < 10 && !ev; attempt++) {
      const tx = await connection.getTransaction(sig, { commitment: "confirmed", maxSupportedTransactionVersion: 0 });
      if (tx) ev = findEvent(tx.meta && tx.meta.logMessages, MINT);
      if (!ev) await sleep(1500);
    }
    if (!ev) {
      missingEvents++;
      console.log("Событие DistributionEvent не найдено (смотрите Explorer).");
      continue;
    }
    console.log(`Собрано:    ${fmt(ev.total, D)} TAPR`);
    console.log(`Сожжено:    ${fmt(ev.burned, D)} TAPR  (${pct(ev.burned, ev.total)})`);
    console.log(`Награда:    ${fmt(ev.reward, D)} TAPR  (${pct(ev.reward, ev.total)})`);
    totals.collected += ev.total;
    totals.burned += ev.burned;
    totals.reward += ev.reward;
  }

  // 8. Итоги
  const supplyAfter = (await getMint(connection, MINT, "confirmed", TOKEN_2022_PROGRAM_ID)).supply;
  const vaultAfter = await balanceOrZero(connection, vault);
  const callerAfter = await balanceOrZero(connection, callerAta);

  line("Итоги");
  console.log(`Собрано комиссий:  ${fmt(totals.collected, D)} TAPR`);
  console.log(`Сожжено:           ${fmt(totals.burned, D)} TAPR`);
  console.log(`Награда:           ${fmt(totals.reward, D)} TAPR`);
  console.log(`Supply:            ${fmt(supplyBefore, D)} -> ${fmt(supplyAfter, D)} TAPR`);
  console.log(`Хранилище:         ${fmt(vaultBefore, D)} -> ${fmt(vaultAfter, D)} TAPR`);
  console.log(`Баланс caller:     ${fmt(callerBefore, D)} -> ${fmt(callerAfter, D)} TAPR`);
  console.log("Перевод награды тоже облагается transfer fee, поэтому прирост баланса может быть меньше награды.");

  if (!missingEvents && supplyBefore - supplyAfter !== totals.burned) {
    console.log("⚠ Уменьшение supply не равно сожжённому по событиям. Проверьте транзакции в Explorer.");
  }
  if (vaultAfter !== 0n) {
    console.log("⚠ Хранилище после вызова не пустое. Это не должно происходить, проверьте транзакции.");
  }
}

if (require.main === module) {
  main().catch((err) => {
    console.error("Ошибка:", err.message || err);
    process.exit(1);
  });
}

module.exports = { loadEnvFile, expandHome, splitAmount, decodeDistributionEvent, findEvent, buildHarvestIx, parseTokens, fmt, IX_DISCRIMINATOR, EVENT_DISCRIMINATOR, PROGRAM_ID };
