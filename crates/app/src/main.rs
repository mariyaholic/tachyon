use clap::Parser;

fn main() {
    let cli = tachyon::Cli::parse();
    let code = tachyon::run(cli);
    std::process::exit(code);
}
