// Quick test to verify Sepolia connection
use ethers::{
    providers::{Http, Provider},
    types::Address,
};
use std::str::FromStr;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Test Sepolia connection
    let rpc_url = "https://sepolia.infura.io/v3/5aba55261fa3441e9fead225834af9b0";
    let test_address = "0xde01D3Bd612D52d95a6841b2acE7cE25cF74F95c";
    
    println!("🔗 Testing Sepolia connection...");
    println!("RPC URL: {}", rpc_url);
    println!("Test address: {}", test_address);
    
    // Create provider
    let provider = Provider::<Http>::try_from(rpc_url)?;
    
    // Test connection with latest block
    println!("📡 Getting latest block number...");
    let block_number = provider.get_block_number().await?;
    println!("✅ Latest block: {}", block_number);
    
    // Test balance query
    println!("💰 Getting balance for test address...");
    let address = Address::from_str(test_address)?;
    let balance = provider.get_balance(address, None).await?;
    let balance_eth = ethers::utils::format_ether(balance);
    println!("✅ Balance: {} ETH", balance_eth);
    
    println!("🎉 Sepolia connection test successful!");
    
    Ok(())
}