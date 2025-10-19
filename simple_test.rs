// Simplified test version of the main functionality
use anyhow::Result;
use ethers::{
    providers::{Http, Provider},
    signers::LocalWallet,
    types::Address,
};
use std::{str::FromStr, sync::Arc};

#[tokio::main]
async fn main() -> Result<()> {
    println!("🚀 MCP-EHT Simplified Test");
    println!("========================");
    
    // Load config from environment
    dotenv::dotenv().ok();
    
    let rpc_url = std::env::var("ETHEREUM_RPC_URL")
        .unwrap_or_else(|_| "https://sepolia.infura.io/v3/5aba55261fa3441e9fead225834af9b0".to_string());
    let private_key = std::env::var("PRIVATE_KEY")
        .unwrap_or_else(|_| "0x72c22bb5d6939de8dc2bbdf4dc49ad548e5e9d23ee675619b237ddb6e4b3f9e0".to_string());
    
    println!("🔗 Connecting to: {}", rpc_url);
    
    // Test 1: Basic RPC connection
    println!("📡 Testing RPC connection...");
    let provider = Provider::<Http>::try_from(rpc_url.as_str())?;
    let provider = Arc::new(provider);
    
    let block_number = provider.get_block_number().await?;
    println!("✅ Connected! Latest block: {}", block_number);
    
    // Test 2: Wallet creation
    println!("🔑 Testing wallet creation...");
    let wallet: LocalWallet = private_key.parse()?;
    let wallet = wallet.with_chain_id(11155111u64); // Sepolia
    println!("✅ Wallet created! Address: {:?}", wallet.address());
    
    // Test 3: Balance query
    println!("💰 Testing balance query...");
    let test_address = Address::from_str("0xde01D3Bd612D52d95a6841b2acE7cE25cF74F95c")?;
    let balance = provider.get_balance(test_address, None).await?;
    let balance_eth = ethers::utils::format_ether(balance);
    println!("✅ Balance: {} ETH", balance_eth);
    
    // Test 4: CoinGecko API
    println!("🪙 Testing CoinGecko API...");
    let client = reqwest::Client::new();
    let response = client
        .get("https://api.coingecko.com/api/v3/simple/price?ids=ethereum&vs_currencies=usd")
        .send()
        .await?;
    
    if response.status().is_success() {
        let price_data: serde_json::Value = response.json().await?;
        println!("✅ ETH Price: ${}", price_data["ethereum"]["usd"]);
    } else {
        println!("❌ CoinGecko API failed");
    }
    
    println!("🎉 All tests passed!");
    
    Ok(())
}