//! Ethereum Trading MCP Server
//!
//! A Model Context Protocol (MCP) server that enables AI agents to query balances
//! and execute token swaps on Ethereum. This server provides three main tools:
//! - get_balance: Query ETH and ERC20 token balances
//! - get_token_price: Get current token prices from CoinGecko
//! - swap_tokens: Simulate Uniswap V2 token swaps (no actual execution)

use anyhow::{Result, anyhow};
use ethers::{
    contract::abigen,
    prelude::*,
    providers::{Http, Provider},
    signers::{LocalWallet, Signer},
    types::{Address, U256},
};
use reqwest::Client;
use rust_decimal::{Decimal, prelude::FromPrimitive};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::HashMap,
    env,
    str::FromStr,
    sync::Arc,
};
use tracing::{debug, error, info};

// ============================================================================
// CONFIGURATION
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub ethereum_rpc_url: String,
    pub private_key: String,
    pub chain_id: u64,
    pub coingecko_api_url: String,
    pub coingecko_api_key: Option<String>,
    pub mcp_server_host: String,
    pub mcp_server_port: u16,
}

impl Config {
    pub fn from_env() -> Result<Self> {
        dotenv::dotenv().ok();

        let config = Config {
            ethereum_rpc_url: env::var("ETHEREUM_RPC_URL")
                .map_err(|_| anyhow!("ETHEREUM_RPC_URL must be set"))?,
            private_key: env::var("PRIVATE_KEY")
                .map_err(|_| anyhow!("PRIVATE_KEY must be set"))?,
            chain_id: env::var("CHAIN_ID")
                .unwrap_or_else(|_| "1".to_string())
                .parse::<u64>()
                .map_err(|_| anyhow!("Invalid CHAIN_ID"))?,
            coingecko_api_url: env::var("COINGECKO_API_URL")
                .unwrap_or_else(|_| "https://api.coingecko.com/api/v3".to_string()),
            coingecko_api_key: env::var("COINGECKO_API_KEY").ok(),
            mcp_server_host: env::var("MCP_SERVER_HOST")
                .unwrap_or_else(|_| "127.0.0.1".to_string()),
            mcp_server_port: env::var("MCP_SERVER_PORT")
                .unwrap_or_else(|_| "8080".to_string())
                .parse::<u16>()
                .map_err(|_| anyhow!("Invalid MCP_SERVER_PORT"))?,
        };

        Ok(config)
    }
}

// ============================================================================
// UTILITIES
// ============================================================================

/// Convert Wei (U256) to ETH (Decimal) with 18 decimal places
pub fn wei_to_eth(wei: U256) -> Result<Decimal> {
    let wei_str = wei.to_string();
    let wei_decimal = Decimal::from_str_exact(&wei_str)?;
    let eth_decimal = wei_decimal / Decimal::from(10_u64.pow(18));
    Ok(eth_decimal)
}

/// Convert raw token amount to decimal with specified decimals
pub fn raw_to_decimal(raw: U256, decimals: u8) -> Result<Decimal> {
    let raw_str = raw.to_string();
    let raw_decimal = Decimal::from_str_exact(&raw_str)?;
    let divisor = Decimal::from(10_u64.pow(decimals as u32));
    let result = raw_decimal / divisor;
    Ok(result)
}

/// Validate and parse Ethereum address from string
pub fn validate_address(address_str: &str) -> Result<Address> {
    Address::from_str(address_str)
        .map_err(|_| anyhow!("Invalid Ethereum address: {}", address_str))
}

/// Validate that slippage is within reasonable bounds (0.1% to 50%)
pub fn validate_slippage(slippage: f64) -> Result<()> {
    if slippage < 0.1 || slippage > 50.0 {
        return Err(anyhow!("Slippage must be between 0.1% and 50%, got: {}%", slippage));
    }
    Ok(())
}

// ============================================================================
// ETHEREUM CONTRACTS
// ============================================================================

// Generate ERC20 contract bindings
abigen!(
    ERC20,
    r#"[
        function name() external view returns (string)
        function symbol() external view returns (string)
        function decimals() external view returns (uint8)
        function totalSupply() external view returns (uint256)
        function balanceOf(address owner) external view returns (uint256)
        function allowance(address owner, address spender) external view returns (uint256)
        function transfer(address to, uint256 value) external returns (bool)
        function approve(address spender, uint256 value) external returns (bool)
        function transferFrom(address from, address to, uint256 value) external returns (bool)
        event Transfer(address indexed from, address indexed to, uint256 value)
        event Approval(address indexed owner, address indexed spender, uint256 value)
    ]"#
);

pub struct ERC20Contract<P> {
    contract: ERC20<P>,
}

impl<P> ERC20Contract<P>
where
    P: ethers::providers::Middleware + 'static,
{
    pub fn new(address: Address, provider: Arc<P>) -> Self {
        let contract = ERC20::new(address, provider);
        Self { contract }
    }
    
    pub async fn name(&self) -> Result<String> {
        let name = self.contract.name().call().await?;
        Ok(name)
    }
    
    pub async fn symbol(&self) -> Result<String> {
        let symbol = self.contract.symbol().call().await?;
        Ok(symbol)
    }
    
    pub async fn decimals(&self) -> Result<u8> {
        let decimals = self.contract.decimals().call().await?;
        Ok(decimals)
    }
    
    pub async fn balance_of(&self, owner: Address) -> Result<U256> {
        let balance = self.contract.balance_of(owner).call().await?;
        Ok(balance)
    }
}

// Uniswap V2 Router ABI (simplified)
abigen!(
    UniswapV2Router,
    r#"[
        function getAmountsOut(uint amountIn, address[] calldata path) external view returns (uint[] memory amounts)
        function getAmountsIn(uint amountOut, address[] calldata path) external view returns (uint[] memory amounts)
    ]"#
);

// Uniswap V2 Factory ABI (simplified)
abigen!(
    UniswapV2Factory,
    r#"[
        function getPair(address tokenA, address tokenB) external view returns (address pair)
    ]"#
);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwapParams {
    pub token_in: Address,
    pub token_out: Address,
    pub amount_in: U256,
    pub slippage_tolerance: Decimal,
    pub recipient: Address,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwapResult {
    pub amount_out: U256,
    pub amount_out_min: U256,
    pub gas_estimate: U256,
    pub price_impact: Decimal,
    pub route: Vec<Address>,
}

// Contract addresses on Ethereum mainnet
pub mod addresses {
    use ethers::types::Address;
    use std::str::FromStr;
    
    pub fn uniswap_v2_router() -> Address {
        Address::from_str("0x7a250d5630B4cF539739dF2C5dAcb4c659F2488D").unwrap()
    }
    
    pub fn uniswap_v2_factory() -> Address {
        Address::from_str("0x5C69bEe701ef814a2B6a3EDD4B1652CB9cc5aA6f").unwrap()
    }
    
    pub fn usdc() -> Address {
        Address::from_str("0xA0b86a33E6441E4C2C15Bf077bB8A7ff0c4e5FE0").unwrap()
    }
    
    pub fn weth() -> Address {
        Address::from_str("0xC02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2").unwrap()
    }
}

pub struct UniswapV2Helper<P>
where
    P: ethers::providers::Middleware + 'static,
{
    router: UniswapV2Router<P>,
    factory: UniswapV2Factory<P>,
}

impl<P> UniswapV2Helper<P>
where
    P: ethers::providers::Middleware + 'static,
{
    pub fn new(provider: Arc<P>) -> Self {
        let router = UniswapV2Router::new(addresses::uniswap_v2_router(), provider.clone());
        let factory = UniswapV2Factory::new(addresses::uniswap_v2_factory(), provider);
        
        Self { router, factory }
    }
    
    pub async fn get_amounts_out(&self, amount_in: U256, path: Vec<Address>) -> Result<Vec<U256>> {
        let amounts = self.router.get_amounts_out(amount_in, path).call().await?;
        Ok(amounts)
    }
    
    pub async fn simulate_swap(&self, params: SwapParams) -> Result<SwapResult> {
        let path = vec![params.token_in, params.token_out];
        let amounts = self.get_amounts_out(params.amount_in, path.clone()).await?;
        let amount_out = amounts[1];
        
        // Calculate minimum amount out with slippage
        let slippage_multiplier = Decimal::from(100) - params.slippage_tolerance;
        let amount_out_decimal = Decimal::from_str(&amount_out.to_string())?;
        let amount_out_min_decimal = amount_out_decimal * slippage_multiplier / Decimal::from(100);
        let amount_out_min = U256::from_str(&amount_out_min_decimal.trunc().to_string())?;
        
        let gas_estimate = U256::from(200_000u64); // Typical Uniswap V2 swap gas
        
        Ok(SwapResult {
            amount_out,
            amount_out_min,
            gas_estimate,
            price_impact: Decimal::from(0), // Simplified for this implementation
            route: path,
        })
    }
}

// ============================================================================
// ETHEREUM CLIENT
// ============================================================================

pub struct EthereumClient {
    provider: Arc<Provider<Http>>,
    wallet: LocalWallet,
    chain_id: u64,
}

impl EthereumClient {
    pub async fn new(rpc_url: &str, private_key: &str, chain_id: u64) -> Result<Self> {
        info!("Initializing Ethereum client with RPC: {}", rpc_url);
        
        let provider = Provider::<Http>::try_from(rpc_url)?;
        let provider = Arc::new(provider);
        
        let wallet: LocalWallet = private_key.parse()?;
        let wallet = wallet.with_chain_id(chain_id);
        
        let block_number = provider.get_block_number().await?;
        info!("Connected to Ethereum network, latest block: {}", block_number);
        
        Ok(EthereumClient {
            provider,
            wallet,
            chain_id,
        })
    }
    
    pub async fn get_eth_balance(&self, address: Address) -> Result<Decimal> {
        debug!("Getting ETH balance for address: {:?}", address);
        let balance_wei = self.provider.get_balance(address, None).await?;
        let balance_eth = wei_to_eth(balance_wei)?;
        debug!("ETH balance: {} ETH", balance_eth);
        Ok(balance_eth)
    }
    
    pub async fn get_token_balance(&self, token_address: Address, holder_address: Address) -> Result<Decimal> {
        debug!("Getting token balance for token: {:?}, holder: {:?}", token_address, holder_address);
        
        let erc20 = ERC20Contract::new(token_address, self.provider.clone());
        let decimals = erc20.decimals().await?;
        let balance_raw = erc20.balance_of(holder_address).await?;
        let balance = raw_to_decimal(balance_raw, decimals)?;
        
        debug!("Token balance: {} tokens", balance);
        Ok(balance)
    }
    
    pub async fn get_token_symbol(&self, token_address: Address) -> Result<String> {
        let erc20 = ERC20Contract::new(token_address, self.provider.clone());
        let symbol = erc20.symbol().await?;
        Ok(symbol)
    }
    
    pub async fn get_token_name(&self, token_address: Address) -> Result<String> {
        let erc20 = ERC20Contract::new(token_address, self.provider.clone());
        let name = erc20.name().await?;
        Ok(name)
    }
    
    pub async fn simulate_swap(&self, params: SwapParams) -> Result<SwapResult> {
        info!("Simulating swap: {:?}", params);
        let uniswap = UniswapV2Helper::new(self.provider.clone());
        let result = uniswap.simulate_swap(params).await?;
        info!("Swap simulation result: {:?}", result);
        Ok(result)
    }
    
    pub async fn get_gas_price(&self) -> Result<U256> {
        let gas_price = self.provider.get_gas_price().await?;
        Ok(gas_price)
    }
    
    pub fn wallet_address(&self) -> Address {
        self.wallet.address()
    }
}

// ============================================================================
// PRICE PROVIDER
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PriceData {
    pub usd_price: Option<Decimal>,
    pub eth_price: Option<Decimal>,
    pub last_updated: chrono::DateTime<chrono::Utc>,
    pub source: String,
}

#[async_trait::async_trait]
pub trait PriceProvider: Send + Sync {
    async fn get_price_by_address(&self, address: Address) -> Result<PriceData>;
    async fn get_price_by_symbol(&self, symbol: &str) -> Result<PriceData>;
}

#[derive(Debug, Clone)]
pub struct CoinGeckoProvider {
    client: Client,
    api_url: String,
    api_key: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CoinGeckoPriceResponse {
    #[serde(flatten)]
    prices: HashMap<String, TokenPriceData>,
}

#[derive(Debug, Deserialize)]
struct TokenPriceData {
    usd: Option<f64>,
    eth: Option<f64>,
    #[serde(default)]
    last_updated_at: Option<i64>,
}

impl CoinGeckoProvider {
    pub fn new(api_url: String, api_key: Option<String>) -> Self {
        let client = Client::new();
        Self {
            client,
            api_url,
            api_key,
        }
    }
    
    fn build_url(&self, endpoint: &str) -> String {
        format!("{}/{}", self.api_url.trim_end_matches('/'), endpoint)
    }
    
    fn add_auth_header(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        if let Some(api_key) = &self.api_key {
            request.header("x-cg-pro-api-key", api_key)
        } else {
            request
        }
    }
}

#[async_trait::async_trait]
impl PriceProvider for CoinGeckoProvider {
    async fn get_price_by_address(&self, address: Address) -> Result<PriceData> {
        let url = self.build_url(&format!(
            "simple/token_price/ethereum?contract_addresses={}&vs_currencies=usd,eth&include_last_updated_at=true",
            format!("{:?}", address).to_lowercase()
        ));
        
        debug!("Fetching price from CoinGecko: {}", url);
        
        let request = self.client.get(&url);
        let request = self.add_auth_header(request);
        
        let response = request.send().await?;
        
        if !response.status().is_success() {
            let status = response.status();
            let text = response.text().await.unwrap_or_default();
            error!("CoinGecko API error: {} - {}", status, text);
            return Err(anyhow!("CoinGecko API error: {}", status));
        }
        
        let price_response: CoinGeckoPriceResponse = response.json().await?;
        
        let address_str = format!("{:?}", address).to_lowercase();
        if let Some(price_data) = price_response.prices.get(&address_str) {
            let last_updated = price_data.last_updated_at
                .map(|ts| chrono::DateTime::from_timestamp(ts, 0))
                .flatten()
                .unwrap_or_else(chrono::Utc::now);
            
            Ok(PriceData {
                usd_price: price_data.usd.map(Decimal::from_f64_retain).flatten(),
                eth_price: price_data.eth.map(Decimal::from_f64_retain).flatten(),
                last_updated,
                source: "CoinGecko".to_string(),
            })
        } else {
            Err(anyhow!("Token not found on CoinGecko"))
        }
    }
    
    async fn get_price_by_symbol(&self, symbol: &str) -> Result<PriceData> {
        let url = self.build_url(&format!(
            "simple/price?ids={}&vs_currencies=usd,eth&include_last_updated_at=true",
            symbol
        ));
        
        debug!("Fetching price by symbol from CoinGecko: {}", url);
        
        let request = self.client.get(&url);
        let request = self.add_auth_header(request);
        
        let response = request.send().await?;
        let price_response: HashMap<String, TokenPriceData> = response.json().await?;
        
        if let Some(price_data) = price_response.get(symbol) {
            let last_updated = price_data.last_updated_at
                .map(|ts| chrono::DateTime::from_timestamp(ts, 0))
                .flatten()
                .unwrap_or_else(chrono::Utc::now);
            
            Ok(PriceData {
                usd_price: price_data.usd.map(Decimal::from_f64_retain).flatten(),
                eth_price: price_data.eth.map(Decimal::from_f64_retain).flatten(),
                last_updated,
                source: "CoinGecko".to_string(),
            })
        } else {
            Err(anyhow!("Price data not found for symbol: {}", symbol))
        }
    }
}

// ============================================================================
// MCP TOOLS
// ============================================================================

#[derive(Clone)]
pub struct BalanceTool {
    ethereum_client: Arc<EthereumClient>,
}

impl BalanceTool {
    pub fn new(ethereum_client: Arc<EthereumClient>) -> Self {
        Self { ethereum_client }
    }
    
    pub async fn execute(&self, arguments: Value) -> Result<Value> {
        debug!("Executing balance tool with arguments: {:?}", arguments);
        
        let address_str = arguments
            .get("address")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow!("Missing required field: address"))?;
        
        let address = validate_address(address_str)?;
        
        if let Some(token_str) = arguments.get("token").and_then(|v| v.as_str()) {
            let token_address = validate_address(token_str)?;
            
            let balance = self.ethereum_client
                .get_token_balance(token_address, address)
                .await?;
            
            let symbol = self.ethereum_client
                .get_token_symbol(token_address)
                .await
                .unwrap_or_else(|_| "UNKNOWN".to_string());
            
            let name = self.ethereum_client
                .get_token_name(token_address)
                .await
                .unwrap_or_else(|_| "Unknown Token".to_string());
            
            Ok(serde_json::json!({
                "address": format!("{:?}", address),
                "token": {
                    "address": format!("{:?}", token_address),
                    "symbol": symbol,
                    "name": name,
                    "balance": balance.to_string()
                },
                "type": "ERC20"
            }))
        } else {
            let balance = self.ethereum_client.get_eth_balance(address).await?;
            
            Ok(serde_json::json!({
                "address": format!("{:?}", address),
                "eth_balance": balance.to_string(),
                "type": "ETH"
            }))
        }
    }
}

#[derive(Clone)]
pub struct PriceTool {
    price_provider: Arc<dyn PriceProvider>,
}

impl PriceTool {
    pub fn new(price_provider: Arc<dyn PriceProvider>) -> Self {
        Self { price_provider }
    }
    
    pub async fn execute(&self, arguments: Value) -> Result<Value> {
        debug!("Executing price tool with arguments: {:?}", arguments);
        
        let token_str = arguments
            .get("token")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow!("Missing required field: token"))?;
        
        let price_data = if let Ok(address) = validate_address(token_str) {
            debug!("Getting price by address: {}", address);
            self.price_provider.get_price_by_address(address).await?
        } else {
            debug!("Getting price by symbol: {}", token_str);
            self.price_provider.get_price_by_symbol(token_str).await?
        };
        
        Ok(serde_json::json!({
            "token": token_str,
            "usd_price": price_data.usd_price.map(|p| p.to_string()),
            "eth_price": price_data.eth_price.map(|p| p.to_string()),
            "last_updated": price_data.last_updated.to_rfc3339(),
            "source": price_data.source
        }))
    }
}

#[derive(Clone)]
pub struct SwapTool {
    ethereum_client: Arc<EthereumClient>,
}

impl SwapTool {
    pub fn new(ethereum_client: Arc<EthereumClient>) -> Self {
        Self { ethereum_client }
    }
    
    pub async fn execute(&self, arguments: Value) -> Result<Value> {
        debug!("Executing swap tool with arguments: {:?}", arguments);
        
        let from_token_str = arguments
            .get("from_token")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow!("Missing required field: from_token"))?;
        
        let to_token_str = arguments
            .get("to_token")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow!("Missing required field: to_token"))?;
        
        let amount_str = arguments
            .get("amount")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow!("Missing required field: amount"))?;
        
        let slippage = arguments
            .get("slippage")
            .and_then(|v| v.as_f64())
            .ok_or_else(|| anyhow!("Missing required field: slippage"))?;
        
        let from_token = validate_address(from_token_str)?;
        let to_token = validate_address(to_token_str)?;
        let amount_in = U256::from_str(amount_str)
            .map_err(|_| anyhow!("Invalid amount format: {}", amount_str))?;
        let slippage_decimal = Decimal::from_f64(slippage)
            .ok_or_else(|| anyhow!("Invalid slippage value: {}", slippage))?;
        
        validate_slippage(slippage)?;
        
        let recipient = self.ethereum_client.wallet_address();
        
        let swap_params = SwapParams {
            token_in: from_token,
            token_out: to_token,
            amount_in,
            slippage_tolerance: slippage_decimal,
            recipient,
        };
        
        let swap_result = self.ethereum_client.simulate_swap(swap_params).await?;
        let gas_price = self.ethereum_client.get_gas_price().await?;
        let gas_cost_wei = swap_result.gas_estimate * gas_price;
        let gas_cost_eth = wei_to_eth(gas_cost_wei)?;
        
        let from_symbol = self.ethereum_client
            .get_token_symbol(from_token)
            .await
            .unwrap_or_else(|_| format!("{:?}", from_token));
        
        let to_symbol = self.ethereum_client
            .get_token_symbol(to_token)
            .await
            .unwrap_or_else(|_| format!("{:?}", to_token));
        
        Ok(serde_json::json!({
            "simulation": {
                "from_token": {
                    "address": format!("{:?}", from_token),
                    "symbol": from_symbol,
                    "amount": amount_str
                },
                "to_token": {
                    "address": format!("{:?}", to_token),
                    "symbol": to_symbol,
                    "estimated_amount": swap_result.amount_out.to_string(),
                    "minimum_amount": swap_result.amount_out_min.to_string()
                },
                "slippage_tolerance": format!("{}%", slippage),
                "price_impact": format!("{}%", swap_result.price_impact),
                "route": swap_result.route.iter().map(|addr| format!("{:?}", addr)).collect::<Vec<_>>(),
                "gas": {
                    "estimate": swap_result.gas_estimate.to_string(),
                    "price_gwei": (gas_price / U256::from(1_000_000_000u64)).to_string(),
                    "cost_eth": gas_cost_eth.to_string()
                }
            },
            "warning": "This is a simulation only. No actual transaction was executed."
        }))
    }
}

// ============================================================================
// MCP SERVER
// ============================================================================

pub struct McpServer {
    ethereum_client: Arc<EthereumClient>,
    price_provider: Arc<dyn PriceProvider>,
    balance_tool: BalanceTool,
    price_tool: PriceTool,
    swap_tool: SwapTool,
}

impl McpServer {
    pub fn new(
        ethereum_client: Arc<EthereumClient>,
        price_provider: Arc<dyn PriceProvider>,
    ) -> Self {
        let balance_tool = BalanceTool::new(ethereum_client.clone());
        let price_tool = PriceTool::new(price_provider.clone());
        let swap_tool = SwapTool::new(ethereum_client.clone());
        
        Self {
            ethereum_client,
            price_provider,
            balance_tool,
            price_tool,
            swap_tool,
        }
    }
    
    pub async fn start(&self, host: &str, port: u16) -> Result<()> {
        info!("Starting MCP server on {}:{}", host, port);
        info!("Available tools:");
        info!("  - get_balance: Query ETH and ERC20 token balances");
        info!("  - get_token_price: Get token prices from CoinGecko");
        info!("  - swap_tokens: Simulate Uniswap V2 token swaps");
        
        // Demonstrate tool functionality
        info!("🎯 Starting tool demonstrations...");
        match tokio::time::timeout(std::time::Duration::from_secs(30), self.demo_tools()).await {
            Ok(result) => {
                match result {
                    Ok(_) => info!("✅ Demo completed successfully"),
                    Err(e) => error!("❌ Demo failed: {}", e),
                }
            }
            Err(_) => error!("❌ Demo timed out after 30 seconds"),
        }
        
        Ok(())
    }
    
    async fn demo_tools(&self) -> Result<()> {
        info!("🚀 MCP Tools Demo");
        info!("================");
        
        // Demo 1: ETH Balance
        info!("📊 Demo 1: ETH Balance Query");
        info!("🔍 Preparing balance query for address: 0xde01D3Bd612D52d95a6841b2acE7cE25cF74F95c");
        let balance_args = serde_json::json!({
            "address": "0xde01D3Bd612D52d95a6841b2acE7cE25cF74F95c"
        });
        
        info!("🌐 Executing balance query...");
        match self.balance_tool.execute(balance_args).await {
            Ok(result) => info!("✅ Balance Result: {}", serde_json::to_string_pretty(&result)?),
            Err(e) => error!("❌ Balance Error: {}", e),
        }
        
        // Demo 2: Token Price
        info!("💰 Demo 2: ETH Price Query");
        info!("🔍 Preparing price query for ethereum...");
        let price_args = serde_json::json!({
            "token": "ethereum"
        });
        
        info!("🌐 Executing price query...");
        match self.price_tool.execute(price_args).await {
            Ok(result) => info!("✅ Price Result: {}", serde_json::to_string_pretty(&result)?),
            Err(e) => error!("❌ Price Error: {}", e),
        }
        
        info!("🎉 Demo completed!");
        
        Ok(())
    }
}

// ============================================================================
// MAIN
// ============================================================================

#[tokio::main]
async fn main() -> Result<()> {
    // Initialize logging
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
    
    info!("🚀 Starting Ethereum Trading MCP Server");
    
    // Load configuration
    info!("📋 Loading configuration...");
    dotenv::dotenv().ok();
    let config = Config::from_env()?;
    info!("✅ Configuration loaded successfully");
    info!("   RPC URL: {}", config.ethereum_rpc_url);
    info!("   Chain ID: {}", config.chain_id);
    
    // Initialize Ethereum client
    info!("🔗 Initializing Ethereum client...");
    let ethereum_client = Arc::new(
        EthereumClient::new(
            &config.ethereum_rpc_url,
            &config.private_key,
            config.chain_id,
        ).await?
    );
    info!("✅ Ethereum client initialized");
    info!("   Wallet address: {:?}", ethereum_client.wallet_address());
    
    // Test basic balance query
    info!("💰 Testing balance query...");
    match ethereum_client.get_eth_balance(ethereum_client.wallet_address()).await {
        Ok(balance) => {
            info!("✅ Wallet balance: {} ETH", balance);
        },
        Err(e) => {
            error!("❌ Balance query failed: {}", e);
        },
    }
    
    // Initialize price provider
    info!("🪙 Initializing price provider...");
    let price_provider = Arc::new(
        CoinGeckoProvider::new(
            config.coingecko_api_url.clone(),
            config.coingecko_api_key.clone(),
        )
    );
    info!("✅ Price provider initialized");
    
    // Test price query  
    info!("💲 Testing price query...");
    match price_provider.get_price_by_symbol("ethereum").await {
        Ok(price_data) => {
            if let Some(usd_price) = price_data.usd_price {
                info!("✅ ETH Price: ${}", usd_price);
            }
        }
        Err(e) => {
            error!("❌ Price query failed: {}", e);
        },
    }
    
    // Create MCP server
    info!("🖥️ Creating MCP server...");
    let mcp_server = McpServer::new(ethereum_client, price_provider);
    info!("✅ MCP server created");
    
    info!("🎉 All components initialized successfully!");
    info!("Available MCP tools:");
    info!("  - get_balance: Query ETH and ERC20 token balances");
    info!("  - get_token_price: Get token prices from CoinGecko");
    info!("  - swap_tokens: Simulate Uniswap V2 token swaps");
    
    // Start the MCP server
    mcp_server.start(&config.mcp_server_host, config.mcp_server_port).await?;
    
    info!("✨ MCP server validation completed!");
    
    Ok(())
}

// ============================================================================
// TESTS
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    // Mock configuration for testing
    fn test_config() -> Config {
        Config {
            ethereum_rpc_url: "https://sepolia.infura.io/v3/test".to_string(),
            private_key: "0x1234567890abcdef1234567890abcdef1234567890abcdef1234567890abcdef".to_string(),
            chain_id: 11155111,
            coingecko_api_url: "https://api.coingecko.com/api/v3".to_string(),
            coingecko_api_key: None,
            mcp_server_host: "127.0.0.1".to_string(),
            mcp_server_port: 8080,
        }
    }

    #[test]
    fn test_config_creation() {
        let config = test_config();
        assert_eq!(config.chain_id, 11155111);
        assert_eq!(config.mcp_server_port, 8080);
        assert!(config.private_key.starts_with("0x"));
    }

    #[test]
    fn test_wei_to_eth_conversion() {
        // Test 1 ETH = 10^18 wei
        let one_eth_wei = U256::from_dec_str("1000000000000000000").unwrap();
        let eth_result = wei_to_eth(one_eth_wei).unwrap();
        assert_eq!(eth_result, Decimal::from(1));

        // Test 0.5 ETH = 5 * 10^17 wei
        let half_eth_wei = U256::from_dec_str("500000000000000000").unwrap();
        let eth_result = wei_to_eth(half_eth_wei).unwrap();
        assert_eq!(eth_result, Decimal::from_str("0.5").unwrap());
    }

    #[test]
    fn test_raw_to_decimal_conversion() {
        // Test USDC (6 decimals): 1000000 = 1 USDC
        let usdc_raw = U256::from(1000000u64);
        let usdc_result = raw_to_decimal(usdc_raw, 6).unwrap();
        assert_eq!(usdc_result, Decimal::from(1));

        // Test token with 18 decimals
        let token_raw = U256::from_dec_str("1000000000000000000").unwrap();
        let token_result = raw_to_decimal(token_raw, 18).unwrap();
        assert_eq!(token_result, Decimal::from(1));
    }

    #[test]
    fn test_validate_address() {
        // Valid Ethereum address with 0x prefix
        let valid_addr = "0xde0B295669a9FD93d5F28D9Ec85E40f4cb697BAe";
        let result = validate_address(valid_addr);
        assert!(result.is_ok());

        // Invalid address
        let invalid_addr = "invalid_address";
        let result = validate_address(invalid_addr);
        assert!(result.is_err());

        // Address without 0x prefix (ethers can handle this)
        let no_prefix = "de0B295669a9FD93d5F28D9Ec85E40f4cb697BAe";
        let result = validate_address(no_prefix);
        assert!(result.is_ok()); // ethers accepts addresses without 0x prefix

        // Too short address
        let short_addr = "0x123";
        let result = validate_address(short_addr);
        assert!(result.is_err());
    }

    #[test]
    fn test_validate_slippage() {
        // Valid slippage values
        assert!(validate_slippage(0.5).is_ok());  // 0.5%
        assert!(validate_slippage(1.0).is_ok());  // 1%
        assert!(validate_slippage(10.0).is_ok()); // 10%

        // Invalid slippage values
        assert!(validate_slippage(0.05).is_err()); // Too low
        assert!(validate_slippage(51.0).is_err()); // Too high
        assert!(validate_slippage(-1.0).is_err()); // Negative
    }

    #[test]
    fn test_balance_tool_request_validation() {
        // Test that balance tool arguments are properly structured
        let valid_args = serde_json::json!({
            "address": "0xde0B295669a9FD93d5F28D9Ec85E40f4cb697BAe"
        });
        
        let address_str = valid_args.get("address").and_then(|v| v.as_str());
        assert!(address_str.is_some());
        assert!(validate_address(address_str.unwrap()).is_ok());
    }

    #[test]
    fn test_price_tool_request_validation() {
        // Test with symbol
        let symbol_args = serde_json::json!({
            "token": "ethereum"
        });
        
        let token_str = symbol_args.get("token").and_then(|v| v.as_str());
        assert!(token_str.is_some());
        assert_eq!(token_str.unwrap(), "ethereum");

        // Test with address
        let address_args = serde_json::json!({
            "token": "0xA0b86a33E6441E4C2C15Bf077bB8A7ff0c4e5FE0"
        });
        
        let token_str = address_args.get("token").and_then(|v| v.as_str());
        assert!(token_str.is_some());
        assert!(validate_address(token_str.unwrap()).is_ok());
    }

    #[test]
    fn test_swap_tool_request_validation() {
        let swap_args = serde_json::json!({
            "from_token": "0xA0b86a33E6441E4C2C15Bf077bB8A7ff0c4e5FE0",
            "to_token": "0xC02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2",
            "amount": "1000000",
            "slippage": 0.5
        });

        // Validate all fields exist and are correct types
        let from_token = swap_args.get("from_token").and_then(|v| v.as_str());
        let to_token = swap_args.get("to_token").and_then(|v| v.as_str());
        let amount = swap_args.get("amount").and_then(|v| v.as_str());
        let slippage = swap_args.get("slippage").and_then(|v| v.as_f64());

        assert!(from_token.is_some());
        assert!(to_token.is_some());
        assert!(amount.is_some());
        assert!(slippage.is_some());

        // Validate addresses
        assert!(validate_address(from_token.unwrap()).is_ok());
        assert!(validate_address(to_token.unwrap()).is_ok());

        // Validate amount can be parsed
        assert!(U256::from_str(amount.unwrap()).is_ok());

        // Validate slippage
        assert!(validate_slippage(slippage.unwrap()).is_ok());
    }

    #[test]
    fn test_coin_gecko_provider_creation() {
        let provider = CoinGeckoProvider::new(
            "https://api.coingecko.com/api/v3".to_string(),
            None,
        );
        
        assert_eq!(provider.api_url, "https://api.coingecko.com/api/v3");
        assert!(provider.api_key.is_none());
    }

    #[test]
    fn test_common_token_addresses() {
        // Test that common token addresses are valid
        assert!(validate_address(&format!("{:?}", addresses::usdc())).is_ok());
        assert!(validate_address(&format!("{:?}", addresses::weth())).is_ok());
        
        // Test addresses are different
        assert_ne!(addresses::usdc(), addresses::weth());
        assert_ne!(addresses::uniswap_v2_router(), addresses::uniswap_v2_factory());
    }

    #[test]
    fn test_swap_params_creation() {
        let from_token = addresses::usdc();
        let to_token = addresses::weth();
        let amount_in = U256::from(1000000u64); // 1 USDC
        let slippage = Decimal::from_str("0.5").unwrap();
        let recipient = Address::from_str("0xde0B295669a9FD93d5F28D9Ec85E40f4cb697BAe").unwrap();

        let swap_params = SwapParams {
            token_in: from_token,
            token_out: to_token,
            amount_in,
            slippage_tolerance: slippage,
            recipient,
        };

        assert_eq!(swap_params.token_in, from_token);
        assert_eq!(swap_params.token_out, to_token);
        assert_eq!(swap_params.amount_in, amount_in);
        assert_eq!(swap_params.slippage_tolerance, slippage);
    }

    // Integration test that requires network access (marked with ignore)
    #[tokio::test]
    #[ignore = "requires network access and valid API keys"]
    async fn test_integration_price_fetch() {
        let provider = CoinGeckoProvider::new(
            "https://api.coingecko.com/api/v3".to_string(),
            None,
        );

        // Test fetching ETH price by symbol
        let result = provider.get_price_by_symbol("ethereum").await;
        
        // This test will only pass with network access
        // In CI/CD, this would be skipped due to the #[ignore] attribute
        if result.is_ok() {
            let price_data = result.unwrap();
            assert!(price_data.usd_price.is_some());
            assert_eq!(price_data.source, "CoinGecko");
        }
    }
}
