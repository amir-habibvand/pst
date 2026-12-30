fn main() {
    if let Err(e) = pst::cli::main() {
        eprintln!("pst: {e:#}");
        std::process::exit(1);
    }
}
