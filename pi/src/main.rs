//! AMIS-Reader auf dem Raspberry Pi: MQTT-Logger, HTTP-API und Loeschbefehl
//! in einem Programm.

mod api;
mod db;
mod loeschen;
mod pv;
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
    /// AMIS-Reader neu starten (wie der Knopf "Neustart" in seiner Weboberflaeche)
    Neustart {
        /// Adresse des AMIS-Readers
        #[arg(long, env = "AMIS_HOST", default_value = "10.0.0.99")]
        host: String,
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
        Cmd::Neustart { host } => {
            rt()?.block_on(rest::restart_amis(&host))?;
            println!(
                "Neustart-Befehl an {host} gesendet - der AMIS-Reader ist in etwa 30 s wieder da."
            );
            Ok(())
        }
    }
}
