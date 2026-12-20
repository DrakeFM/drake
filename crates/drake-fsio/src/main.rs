use drake_fsio::headless::mode::{parse_helper_args, run, HelperArgs};

fn main() {
    let argv: Vec<std::ffi::OsString> = std::env::args_os().collect();
    let code = match parse_helper_args(&argv) {
        HelperArgs::Abi => {
            println!("{}", drake_fsio::HELPER_ABI);
            0
        }
        HelperArgs::Version => {
            println!("drake-fsio {}", drake_core::version::marker());
            0
        }
        HelperArgs::Mode(mode) => run(mode),
        HelperArgs::NotAHelperCall => {
            eprintln!("drake-fsio: internal helper of drake; run `drake` instead");
            2
        }
    };
    std::process::exit(code);
}
