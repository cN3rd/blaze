//! Text form of recorded choices for existing saved-tape tests.

use core::alloc::Allocator;
use core::fmt;
use crate::Tape;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem { NotANumber, TooLarge, BadRun, ExtraSpace, TooLong }
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextError { pub at: usize, pub problem: Problem }
impl fmt::Display for TextError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the tape's text at byte {}: {:?}", self.at, self.problem)
    }
}
impl std::error::Error for TextError {}

pub fn print(values: &[u64]) -> String {
    let mut out = String::new();
    let mut index = 0;
    let last = values.iter().rposition(|&value| value != 0).map_or(0, |at| at + 1);
    while index < last {
        if !out.is_empty() { out.push(' '); }
        if values[index] == 0 {
            let end = index + values[index..last].iter().take_while(|&&value| value == 0).count();
            if end - index >= 2 {
                out.push_str(&format!("0*{}", end - index));
                index = end;
                continue;
            }
        }
        out.push_str(&values[index].to_string());
        index += 1;
    }
    out
}

pub fn parse(text: &str) -> Result<Vec<u64>, TextError> {
    let mut out = Vec::new();
    if text.is_empty() { return Ok(out); }
    let mut offset = 0;
    for token in text.split(' ') {
        let error = |problem| TextError { at: offset, problem };
        if token.is_empty() { return Err(error(Problem::ExtraSpace)); }
        let (count, value) = if let Some(run) = token.strip_prefix("0*") {
            if run.is_empty() || !run.bytes().all(|byte| byte.is_ascii_digit()) { return Err(error(Problem::BadRun)); }
            let count: usize = run.parse().map_err(|_| error(Problem::TooLong))?;
            if count < 2 { return Err(error(Problem::BadRun)); }
            (count, 0)
        } else {
            if !token.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err(error(if token.contains('*') { Problem::BadRun } else { Problem::NotANumber }));
            }
            (1, token.parse::<u64>().map_err(|_| error(Problem::TooLarge))?)
        };
        if count > Tape::MOST_CHOICES as usize - out.len() { return Err(error(Problem::TooLong)); }
        out.resize(out.len() + count, value);
        offset += token.len() + 1;
    }
    Ok(out)
}
pub fn parse_in<A: Allocator>(text: &str, alloc: A) -> Result<blaze_own::Vec<u64, A>, TextError> {
    let values = parse(text)?;
    let mut out = blaze_own::Vec::new_in(alloc);
    out.extend_from_slice(&values);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn runs_round_trip_and_oversized_runs_are_rejected() {
        let values = [2, 0, 0, 0, 255, 0, 0];
        assert_eq!(parse(&print(&values)).unwrap(), &values[..5]);
        assert_eq!(parse("0*1048577").unwrap_err().problem, Problem::TooLong);
    }
}
