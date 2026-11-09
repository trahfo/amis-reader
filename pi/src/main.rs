//! AMIS-Reader auf dem Raspberry Pi: MQTT-Logger, HTTP-API und Loeschbefehl
//! in einem Programm.

mod api;
mod db;
mod loeschen;
mod logger;
mod rest;

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    version,
    about = "AMIS-Reader: Messwerte per MQTT speichern und abrufen"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Messwerte vom MQTT-Broker empfangen und in SQLite speichern (Dienst amis-logger)
    Logger,
    /// HTTP-API auf Port 8001 (Dienst amis-api)
    Api,
    /// Alle Werte VOR einem Tag loeschen und freien Speicher zeigen; ohne Datum nur Speicherstand
    Loeschen {
        /// Datum JJJJ-MM-TT; geloescht wird alles davor
        datum: Option<String>,
        /// ohne Rueckfrage loeschen
        #[arg(long)]
        ja: bool,
    },
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let rt = || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
    };
    match cli.cmd {
        Cmd::Logger => rt()?.block_on(logger::run()),
        Cmd::Api => rt()?.block_on(api::run()),
        Cmd::Loeschen { datum, ja } => std::process::exit(loeschen::run(datum.as_deref(), ja)?),
    }
}
