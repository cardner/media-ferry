fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = media_ferry::run(&args);
    std::process::exit(code);
}
