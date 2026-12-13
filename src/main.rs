use std::path::PathBuf;

use govbr_mcp::{cnis_pdf, server::GovBr};
use rmcp::{ServiceExt, transport::stdio};

const USAGE: &str = "uso: govbr-mcp [--browse] [--cnis-pdf CAMINHO]";

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let mut browse = false;
    let mut pdf: Option<PathBuf> = None;
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--browse") if !browse => browse = true,
            Some("--cnis-pdf") if pdf.is_none() => match args.next() {
                Some(path) => pdf = Some(path.into()),
                None => usage(),
            },
            _ => usage(),
        }
    }
    // The PDF is read once, before serving; only the summary is kept.
    let summary = match pdf {
        Some(path) => Some(cnis_pdf::summarize(&path).await),
        None => None,
    };
    let Ok(service) = GovBr::new(browse, summary).serve(stdio()).await else {
        std::process::exit(1);
    };
    let _ = service.waiting().await;
}

fn usage() -> ! {
    eprintln!("{USAGE}");
    std::process::exit(2);
}
