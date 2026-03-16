#!/usr/bin/env node
const { Keypair, VersionedTransaction } = require("@solana/web3.js");
const fs = require("fs");
const https = require("https");
require("dotenv").config({ path: ".env" });

const keypair = Keypair.fromSecretKey(Uint8Array.from(JSON.parse(fs.readFileSync(process.env.SOLANA_KEYPAIR_PATH, "utf-8"))));
const USDC = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v";

function fetchJson(url, opts = {}) {
  return new Promise((resolve, reject) => {
    const req = https.request(url, {
      method: opts.method || "GET",
      headers: { "Content-Type": "application/json", "x-api-key": process.env.JUP_API_KEY || "" },
    }, (res) => {
      let d = "";
      res.on("data", (c) => (d += c));
      res.on("end", () => { try { resolve(JSON.parse(d)); } catch { reject(new Error(d.slice(0, 200))); } });
    });
    req.on("error", reject);
    if (opts.body) req.write(opts.body);
    req.end();
  });
}

async function sell(mint, rawAmount, name) {
  console.log(`Selling ${name} (${rawAmount} raw)...`);
  try {
    const params = new URLSearchParams({
      inputMint: mint, outputMint: USDC,
      amount: rawAmount.toString(),
      taker: keypair.publicKey.toBase58(),
      slippageBps: "500",
    });
    const order = await fetchJson(`https://api.jup.ag/ultra/v1/order?${params}`);
    if (order.error || order.errorMessage) {
      console.log(`  Skip: ${order.error || order.errorMessage}`);
      return;
    }
    if (!order.transaction) { console.log("  No transaction returned"); return; }
    console.log(`  outAmount=${order.outAmount}`);
    const vtx = VersionedTransaction.deserialize(Buffer.from(order.transaction, "base64"));
    vtx.sign([keypair]);
    const result = await fetchJson("https://api.jup.ag/ultra/v1/execute", {
      method: "POST",
      body: JSON.stringify({ signedTransaction: Buffer.from(vtx.serialize()).toString("base64"), requestId: order.requestId }),
    });
    console.log(`  ${result.status} sig=${(result.signature || "").slice(0, 30)}`);
  } catch (e) {
    console.log(`  Error: ${e.message.slice(0, 100)}`);
  }
}

(async () => {
  // Jellybean: 1856.146590 tokens @ 6 decimals
  await sell("412zDygnwP9DzitnQVgRKUFFTDmrYScFch6P2k39pump", 1856146590, "Jellybean");
  await new Promise((r) => setTimeout(r, 2000));
  // E9qSLA6T: 2880.748083 tokens @ 6 decimals
  await sell("E9qSLA6TvZCqb8s1ZQYLe2aUyeKafZoimN141jwJKae7", 2880748083, "E9qSLA6T");
  await new Promise((r) => setTimeout(r, 2000));
  // Punch dust: 0.094590 tokens @ 6 decimals
  await sell("NV2RYH954cTJ3ckFUpvfqaQXU4ARqqDH3562nFSpump", 94590, "Punch-dust");
})();
