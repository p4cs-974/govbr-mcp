use std::path::PathBuf;

use govbr_mcp::{
    automation::Automation,
    cnis_pdf,
    picker::Picker,
    server::{CnisPdf, GovBr},
};
use rmcp::{ServiceExt, transport::stdio};

const USAGE: &str =
    "uso: govbr-mcp [--browse] [--automate-cnis] [--cnis-pdf CAMINHO | --pick-cnis]";

/// The operator's choice for the CNIS PDF check. The two flags exclude each other.
enum PdfSource {
    File(PathBuf),
    Pick,
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let raw_args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    if matches!(
        raw_args.as_slice(),
        [arg] if matches!(arg.to_str(), Some("--help" | "-h"))
    ) {
        println!("{USAGE}");
        return;
    }

    let mut browse = false;
    let mut automate_cnis = false;
    let mut source: Option<PdfSource> = None;
    let mut args = raw_args.into_iter();
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--browse") if !browse => browse = true,
            Some("--automate-cnis") if !automate_cnis => automate_cnis = true,
            // A value starting with "--" (or "-h") is a flag, not a path; use ./-- or ./-h to name such a file.
            Some("--cnis-pdf") if source.is_none() => match args.next() {
                Some(path) if !path.as_encoded_bytes().starts_with(b"--") && path != "-h" => {
                    source = Some(PdfSource::File(path.into()));
                }
                _ => usage(),
            },
            Some("--pick-cnis") if source.is_none() => source = Some(PdfSource::Pick),
            _ => usage(),
        }
    }
    // The file is read once, before serving; only the summary is kept. Picker is built once.
    let cnis_pdf = match source {
        None => CnisPdf::Off,
        Some(PdfSource::File(path)) => CnisPdf::Preloaded(cnis_pdf::summarize(&path).await),
        Some(PdfSource::Pick) => CnisPdf::Picker(Picker::new()),
    };
    let automation = automate_cnis.then(Automation::new);
    let Ok(service) = GovBr::with_automation(browse, cnis_pdf, automation.clone())
        .serve(stdio())
        .await
    else {
        std::process::exit(1);
    };
    let _ = service.waiting().await;
    if let Some(automation) = automation {
        automation.shutdown().await;
    }
}

fn usage() -> ! {
    eprintln!("{USAGE}");
    std::process::exit(2);
}
