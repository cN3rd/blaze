//! Map sibling tool failures to CLI diagnostics.

use blaze_cli_cmd::tool_dispatch::{self as cmd, ToolDispatchError};
pub(crate) use blaze_cli_cmd::tool_dispatch::SiblingTool;
use blaze_own::Heap;
use bstd::{Cx, args::Args, entry::Status, env::Env, out::Out};

use crate::CliError;

fn cli_error(error: ToolDispatchError) -> CliError {
    match error {
        ToolDispatchError::Env(error) => error.into(),
        ToolDispatchError::Out(error) => CliError::Out(error),
        ToolDispatchError::UsageText(text) => CliError::UsageText(text),
        ToolDispatchError::Text { what } => CliError::Text { what },
    }
}
pub(crate) fn dispatch_external(
    cx: &Cx,
    args: &Args,
    env: Option<&Env>,
    err: &Out,
    heap: &'static Heap,
) -> Result<Option<Status>, CliError> {
    cmd::dispatch_external(cx, args, env, err, heap).map_err(cli_error)
}

pub(crate) fn dispatch_sibling_tool(
    cx: &Cx,
    tool: SiblingTool,
    args: &Args,
    env: Option<&Env>,
    err: &Out,
    heap: &'static Heap,
) -> Result<Status, CliError> {
    cmd::dispatch_sibling_tool(cx, tool, args, env, err, heap).map_err(cli_error)
}
