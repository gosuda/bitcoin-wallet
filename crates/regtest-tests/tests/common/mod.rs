//! Shared by the end-to-end tests; each one declares `mod common;`.
//!
//! Every test file is a crate of its own and uses only some of what is here,
//! so the rest would be dead code in it.
#![allow(dead_code)]

use std::str::FromStr;
use std::time::Duration;

use bitcoind::BitcoinD;
use electrum_client::ElectrumApi;
use wallet_core::bdk_wallet::keys::bip39::{Language, Mnemonic};
use wallet_core::bdk_wallet::template::Bip84;
use wallet_core::bdk_wallet::{KeychainKind, Wallet as BdkWallet};
use wallet_core::bitcoin::{Address, Amount, Txid};
use wallet_core::{
    AddressType, BackendConfig, BuiltTx, KeyMaterial, MemoryPersister, Network, Recipient,
    WalletConfig, WalletHandle,
};

/// An Esplora-serving `electrs` child process.
struct Electrs {
    process: std::process::Child,
    client: electrum_client::raw_client::RawClient<
        electrum_client::raw_client::ElectrumPlaintextStream,
    >,
    esplora_url: String,
    _work_dir: tempfile::TempDir,
}

impl Electrs {
    fn start(bitcoind: &BitcoinD) -> anyhow::Result<Self> {
        let work_dir = tempfile::TempDir::new()?;
        let cookie = std::fs::read_to_string(&bitcoind.params.cookie_file)?;
        let electrum_url = format!("127.0.0.1:{}", bitcoind::get_available_port()?);
        let monitoring_url = format!("127.0.0.1:{}", bitcoind::get_available_port()?);
        let esplora_url = format!("127.0.0.1:{}", bitcoind::get_available_port()?);
        let exe = std::env::var("ELECTRS_EXE")
            .unwrap_or_else(|_| env!("REGTEST_ESPLORA_ELECTRS").to_string());
        let mut process = std::process::Command::new(exe)
            .args([
                "--db-dir",
                &work_dir.path().to_string_lossy(),
                "--network",
                "regtest",
                "--cookie",
                &cookie,
                "--daemon-rpc-addr",
                &bitcoind.params.rpc_socket.to_string(),
                "--jsonrpc-import",
                "--electrum-rpc-addr",
                &electrum_url,
                "--monitoring-addr",
                &monitoring_url,
                "--http-addr",
                &esplora_url,
            ])
            .stderr(std::process::Stdio::null())
            .spawn()?;

        let start = std::time::Instant::now();
        let client = loop {
            if let Some(status) = process.try_wait()? {
                anyhow::bail!("electrs exited during startup with {status}");
            }
            match electrum_client::raw_client::RawClient::new(
                &electrum_url,
                Some(Duration::from_millis(500)),
            ) {
                Ok(client) => break client,
                Err(_) if start.elapsed() < Duration::from_secs(30) => {
                    std::thread::sleep(Duration::from_millis(200));
                }
                Err(err) => {
                    let _ = process.kill();
                    let _ = process.wait();
                    return Err(err.into());
                }
            }
        };

        Ok(Self {
            process,
            client,
            esplora_url,
            _work_dir: work_dir,
        })
    }

    fn trigger(&self) -> anyhow::Result<()> {
        nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(i32::try_from(self.process.id())?),
            nix::sys::signal::Signal::SIGUSR1,
        )?;
        Ok(())
    }
}

impl Drop for Electrs {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

/// `bitcoind` plus an Esplora-serving `electrs` process pair.
pub struct TestEnv {
    electrs: Electrs,
    bitcoind: BitcoinD,
}

impl TestEnv {
    pub fn new() -> anyhow::Result<Self> {
        let bitcoind = BitcoinD::with_conf(bitcoind::exe_path()?, &bitcoind::Conf::default())?;
        let info: serde_json::Value = bitcoind.client.call("getblockchaininfo", &[])?;
        if info
            .get("initialblockdownload")
            .and_then(|value| value.as_bool())
            .unwrap_or(false)
        {
            let address = bitcoind.client.new_address()?;
            bitcoind.client.generate_to_address(1, &address)?;
        }
        let electrs = Electrs::start(&bitcoind)?;
        Ok(Self { electrs, bitcoind })
    }

    pub fn mine_blocks(&self, count: usize) -> anyhow::Result<()> {
        let address = self.bitcoind.client.new_address()?;
        self.bitcoind.client.generate_to_address(count, &address)?;
        Ok(())
    }

    pub fn send(&self, address: &Address, sat: u64) -> anyhow::Result<Txid> {
        let sent = self
            .bitcoind
            .client
            .send_to_address(address, Amount::from_sat(sat))?;
        Ok(sent.txid()?)
    }

    pub fn wait_until_electrum_sees_block(&self, timeout: Duration) -> anyhow::Result<()> {
        self.electrs.client.block_headers_subscribe()?;
        let start = std::time::Instant::now();
        while start.elapsed() < timeout {
            self.electrs.trigger()?;
            self.electrs.client.ping()?;
            if self.electrs.client.block_headers_pop()?.is_some() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        Err(anyhow::anyhow!(
            "timed out waiting for electrs to get block header"
        ))
    }

    pub fn wait_until_electrum_sees_txid(
        &self,
        txid: Txid,
        timeout: Duration,
    ) -> anyhow::Result<()> {
        let start = std::time::Instant::now();
        while start.elapsed() < timeout {
            if self.electrs.client.transaction_get(&txid).is_ok() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        Err(anyhow::anyhow!(
            "timed out waiting for electrs to get transaction"
        ))
    }
}

pub const TIMEOUT: Duration = Duration::from_secs(60);

pub fn config(url: &str) -> WalletConfig {
    WalletConfig {
        network: Network::Regtest,
        address_type: AddressType::P2wpkh,
        backend: BackendConfig::Esplora { url: url.into() },
    }
}

fn regtest_address(addr: &str) -> Address {
    Address::from_str(addr)
        .expect("wallet address parses")
        .require_network(wallet_core::bitcoin::Network::Regtest)
        .expect("wallet address is regtest")
}

/// `bitcoind` plus an Esplora-serving `electrs`, with coinbase maturity mined
/// so the node has coins to pay us. Returns the Esplora URL beside it.
pub fn start() -> anyhow::Result<(TestEnv, String)> {
    let env = TestEnv::new()?;
    let url = format!("http://{}", env.electrs.esplora_url);
    env.mine_blocks(101)?;
    Ok((env, url))
}

/// Pay `sat` from the node to `address` and wait until the index has it.
/// Returns the payment's txid.
pub fn fund(env: &TestEnv, address: &str, sat: u64) -> anyhow::Result<Txid> {
    let txid = env.send(&regtest_address(address), sat)?;
    env.wait_until_electrum_sees_txid(txid, TIMEOUT)?;
    Ok(txid)
}

/// Mine one block and wait until the index has it.
pub fn confirm(env: &TestEnv) -> anyhow::Result<()> {
    env.mine_blocks(1)?;
    env.wait_until_electrum_sees_block(TIMEOUT)?;
    Ok(())
}

/// Pay `sat` from the node to the wallet's receive address, confirm it and
/// sync the wallet. Returns the payment's txid.
pub async fn fund_and_sync(env: &TestEnv, wallet: &WalletHandle, sat: u64) -> anyhow::Result<Txid> {
    let txid = fund(env, &wallet.address().await, sat)?;
    confirm(env)?;
    wallet.sync().await?;
    Ok(txid)
}

pub async fn open(url: &str, key: &KeyMaterial) -> anyhow::Result<WalletHandle> {
    Ok(WalletHandle::open(config(url), key, Box::new(MemoryPersister::new())).await?)
}

/// A new HD wallet, as the app's "New wallet" makes one.
pub async fn open_new_hd(url: &str) -> anyhow::Result<WalletHandle> {
    let seed = wallet_core::generate_mnemonic(Network::Regtest, AddressType::P2wpkh, 12)?;
    open(url, &KeyMaterial::parse(&seed.words)).await
}

/// A new single-key wallet. As a recipient, its own balance shows what
/// arrived, not what the sender believes it sent.
pub async fn open_new_key(url: &str, address_type: AddressType) -> anyhow::Result<WalletHandle> {
    let key = wallet_core::generate_key(Network::Regtest, address_type)?;
    let key = KeyMaterial::PrivHex(key.priv_hex.clone());
    let config = WalletConfig {
        address_type,
        ..config(url)
    };
    Ok(WalletHandle::open(config, &key, Box::new(MemoryPersister::new())).await?)
}

/// Build, unsigned, a payment of `amount_sat` to `address` alone.
pub async fn build_payment(
    wallet: &WalletHandle,
    address: &str,
    amount_sat: u64,
    fee_rate_sat_vb: f64,
) -> anyhow::Result<BuiltTx> {
    let recipient = Recipient {
        address: address.to_owned(),
        amount_sat,
    };
    Ok(wallet.build_transfer(&[recipient], fee_rate_sat_vb).await?)
}

/// Sign and broadcast `built`, and wait until the index has it.
pub async fn send(env: &TestEnv, wallet: &WalletHandle, built: &BuiltTx) -> anyhow::Result<String> {
    let signed = wallet.sign(&built.psbt_base64).await?;
    let sent = wallet.broadcast(&signed).await?;
    assert_eq!(sent.persist_error, None, "local state must persist");
    env.wait_until_electrum_sees_txid(Txid::from_str(&sent.txid)?, TIMEOUT)?;
    Ok(sent.txid)
}

/// Derive an address straight from the seed with BDK's BIP84 template, so an
/// assertion does not just re-read what the wallet under test believes.
/// `passphrase` is the BIP39 one: it changes the seed, so it changes every
/// address the account derives.
pub fn derived_address(
    words: &str,
    passphrase: Option<&str>,
    keychain: KeychainKind,
    index: u32,
) -> String {
    let mnemonic = Mnemonic::parse_in(Language::English, words).expect("mnemonic parses");
    let passphrase = passphrase.map(str::to_owned);
    let reference = BdkWallet::create(
        Bip84(
            (mnemonic.clone(), passphrase.clone()),
            KeychainKind::External,
        ),
        Bip84((mnemonic, passphrase), KeychainKind::Internal),
    )
    .network(wallet_core::bitcoin::Network::Regtest)
    .create_wallet_no_persist()
    .expect("reference wallet builds");
    reference.peek_address(keychain, index).address.to_string()
}
