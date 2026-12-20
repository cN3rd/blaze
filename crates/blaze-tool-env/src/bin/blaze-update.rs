#![forbid(unsafe_code)]
#![feature(register_tool, custom_inner_attributes)]
#![register_tool(blaze)]

fn main() -> bstd::entry::Exit {
    blaze_tool_env::launch(blaze_tool_rt::sibling::SiblingTool::Update)
}
