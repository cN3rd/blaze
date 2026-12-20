#![forbid(unsafe_code)]
#![feature(register_tool)]
#![register_tool(blaze)]

fn main() -> bstd::entry::Exit {
    blaze_tool_shell::completions_main()
}
