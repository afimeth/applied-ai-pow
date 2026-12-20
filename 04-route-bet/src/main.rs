use n4_routebet::{Request, Route, plan};
use serde::Deserialize;
use std::io::Read;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    request: Request,
    routes: Vec<Route>,
}
fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut input = String::new();
    std::io::stdin()
        .take(1_048_577)
        .read_to_string(&mut input)?;
    if input.len() > 1_048_576 {
        return Err("input too large".into());
    }
    let data: Input = serde_json::from_str(&input)?;
    let result = plan(&data.request, &data.routes)?;
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}
fn main() {
    if let Err(e) = run() {
        eprintln!("routebet: {e}");
        std::process::exit(2);
    }
}
