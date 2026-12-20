#![forbid(unsafe_code)]
#![feature(register_tool)]
#![register_tool(blaze)]

fn main() {
    std::process::exit(blaze_mux::run_from_env());
}
