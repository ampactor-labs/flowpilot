#!/usr/bin/env node
/**
 * Recover stranded tokens + swap SOL → USDC via Jupiter Ultra API.
 * Usage: node scripts/recover-and-swap.js
 */

const { Keypair, Transaction, VersionedTransaction } = require("@solana/web3.js");
const fs = require("fs");
const https = require("https");
const http = require("http");

// Load env
require("dotenv").config({ path: ".env" });

const KEYPAIR_PATH = process.env.SOLANA_KEYPAIR_PATH;
const JUP_API_KEY = process.env.JUP_API_KEY;
const HELIUS_API_KEY = process.env.HELIUS_API_KEY;

const USDC_MINT = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v";
const SOL_MINT = "So11111111111111111111111111111111111111112";

// Jupiter Ultra endpoints
const JUP_BASE = JUP_API_KEY
  ? "https://api.jup.ag"
  : "https://lite-api.jup.ag";

function loadKeypair() {
  const raw = JSON.parse(fs.readFileSync(KEYPAIR_PATH, "utf-8"));
  return Keypair.fromSecretKey(Uint8Array.from(raw));
}

async function fetchJson(url, options = {}) {
  return new Promise((resolve, reject) => {
    const mod = url.startsWith("https") ? https : http;
    const req = mod.request(url, {
      method: options.method || "GET",
      headers: {
        "Content-Type": "application/json",
        ...(JUP_API_KEY ? { "x-api-key": JUP_API_KEY } : {}),
        ...options.headers,
      },
    }, (res) => {
      let data = "";
      res.on("data", (chunk) => (data += chunk));
      res.on("end", () => {
        try {
          resolve(JSON.parse(data));
        } catch {
          reject(new Error(`Failed to parse: ${data.slice(0, 200)}`));
        }
      });
    });
    req.on("error", reject);
    if (options.body) req.write(options.body);
    req.end();
  });
}

async function jupiterSwap(keypair, inputMint, outputMint, amount, slippageBps = 300) {
  const taker = keypair.publicKey.toBase58();
  const params = new URLSearchParams({
    inputMint,
    outputMint,
    amount: amount.toString(),
    taker,
    slippageBps: slippageBps.toString(),
  });

  console.log(`  Fetching order: ${inputMint.slice(0, 8)}→${outputMint.slice(0, 8)} amount=${amount}...`);
  const order = await fetchJson(`${JUP_BASE}/ultra/v1/order?${params}`);

  if (order.error || order.errorCode || order.errorMessage) {
    throw new Error(
      `Order error: ${order.error || order.errorMessage || JSON.stringify(order.errorCode)}`
    );
  }

  if (!order.transaction) {
    throw new Error(`No transaction in order response: ${JSON.stringify(order).slice(0, 200)}`);
  }

  console.log(`  Got order: requestId=${order.requestId}, outAmount=${order.outAmount}`);

  // Decode and sign the transaction
  const txBuffer = Buffer.from(order.transaction, "base64");

  let signedTxBase64;
  try {
    // Try as VersionedTransaction first
    const vtx = VersionedTransaction.deserialize(txBuffer);
    vtx.sign([keypair]);
    signedTxBase64 = Buffer.from(vtx.serialize()).toString("base64");
  } catch {
    // Fallback to legacy Transaction
    const tx = Transaction.from(txBuffer);
    tx.partialSign(keypair);
    signedTxBase64 = tx.serialize().toString("base64");
  }

  console.log("  Submitting signed transaction...");
  const result = await fetchJson(`${JUP_BASE}/ultra/v1/execute`, {
    method: "POST",
    body: JSON.stringify({
      signedTransaction: signedTxBase64,
      requestId: order.requestId,
    }),
  });

  if (result.error) {
    throw new Error(`Execute error: ${result.error} (code=${result.code})`);
  }

  console.log(`  Result: status=${result.status}, sig=${result.signature}`);
  return result;
}

async function main() {
  const keypair = loadKeypair();
  console.log(`Wallet: ${keypair.publicKey.toBase58()}`);

  // Step 1: Swap SOL → USDC (keep reserve for gas)
  console.log("\n=== Step 2: Swapping SOL → USDC ===");
  // Get current SOL balance
  const rpcUrl = `https://mainnet.helius-rpc.com/?api-key=${HELIUS_API_KEY}`;
  const balResp = await fetchJson(rpcUrl, {
    method: "POST",
    body: JSON.stringify({
      jsonrpc: "2.0",
      id: 1,
      method: "getBalance",
      params: [keypair.publicKey.toBase58()],
    }),
  });
  const solLamports = balResp.result?.value || 0;
  const keepLamports = 50_000_000; // 0.05 SOL for gas
  const swapLamports = solLamports - keepLamports;

  console.log(`SOL balance: ${solLamports / 1e9} SOL`);
  console.log(`Keeping: ${keepLamports / 1e9} SOL for gas`);
  console.log(`Swapping: ${swapLamports / 1e9} SOL → USDC`);

  if (swapLamports > 10_000_000) {
    // Only swap if > 0.01 SOL
    try {
      await jupiterSwap(keypair, SOL_MINT, USDC_MINT, swapLamports, 100);
      console.log("  ✓ SOL → USDC swap done!");
    } catch (e) {
      console.error(`  ✗ SOL → USDC swap failed: ${e.message}`);
    }
  } else {
    console.log("  Skipping: not enough SOL to swap");
  }

  // Step 2: Summary
  console.log("\n=== Step 2: Summary ===");
  console.log("Run 'spl-token close' on empty accounts to recover SOL rent.");
  console.log("Done!");
}

main().catch(console.error);
