//! Insert instruction charges after SFI lowering and branch relaxation.

use alloc::vec::Vec;
use blaze_lir::tenant_cert::SpectrePolicy;
use blaze_tier::{TierError, TierName};

use super::{
    SfiEmitConfig,
    mfunc::{EncodedMFunc, MBlock, MEncodeError, MOp},
};
use crate::{aarch64_spectre::SpectreMitigationMode, enc};

#[derive(Clone, Copy)]
pub(super) struct Metering {
    pub(super) entry_words: usize,
    pub(super) bounds_trap: Option<MBlock>,
}

pub(super) fn validate_config(config: SfiEmitConfig) -> Result<(), TierError> {
    if config.fuel_reg != 27
        || config.hostcall_reg != 23
        || config.slice_base_reg != 26
        || config.slice_len_reg != 24
        || config.slice_mask_reg != 25
    {
        return Err(TierError::Refused {
            tier: TierName::Optimizer,
            inst: None,
            what: "instruction metering requires the Tier-1 SFI register ABI",
        });
    }
    match (config.policy, config.spectre_mode) {
        (
            SpectrePolicy::Off,
            SpectreMitigationMode::Uxtw4GiB
            | SpectreMitigationMode::AndMaskPht
            | SpectreMitigationMode::CselSlh,
        )
        | (SpectrePolicy::Slh | SpectrePolicy::Strict, SpectreMitigationMode::CselSlh) => Ok(()),
        (
            SpectrePolicy::Slh | SpectrePolicy::Strict,
            SpectreMitigationMode::AndMaskPht | SpectreMitigationMode::Uxtw4GiB,
        ) => Err(TierError::Refused {
            tier: TierName::Optimizer,
            inst: None,
            what: "instruction metering requires a supported Tier-1 SFI policy",
        }),
    }
}

/// A relative transfer's immediate width and least significant bit.
fn branch_field(word: u32) -> Option<(u32, u32)> {
    match word {
        w if w & 0xfc00_0000 == 0x1400_0000 => Some((26, 0)),
        w if w & 0xff00_0010 == 0x5400_0000 || w & 0x7e00_0000 == 0x3400_0000 => Some((19, 5)),
        w if w & 0x7e00_0000 == 0x3600_0000 => Some((14, 5)),
        _ => None,
    }
}

fn branch_target(word: u32, at: usize, len: usize, width: u32, shift: u32) -> Option<usize> {
    let left = 32 - width;
    let delta = ((word >> shift) << left).cast_signed() >> left;
    let target = at.checked_add_signed(isize::try_from(delta).ok()?)?;
    (target < len).then_some(target)
}

fn patch_branch(
    word: u32,
    from: usize,
    to: usize,
    width: u32,
    shift: u32,
) -> Result<u32, MEncodeError> {
    let distance = to.abs_diff(from);
    let limit = 1usize << (width - 1);
    if distance > limit || (distance == limit && to >= from) {
        return Err(refuse(from, "metered SFI branch out of range"));
    }
    let magnitude = crate::scalar::u32_of(distance)
        .ok_or_else(|| refuse(from, "metered SFI branch displacement exceeds 32 bits"))?;
    let delta = if to < from { magnitude.wrapping_neg() } else { magnitude };
    let mask = (1 << width) - 1;
    Ok((word & !(mask << shift)) | ((delta & mask) << shift))
}

fn refuse(at: usize, what: &'static str) -> MEncodeError {
    match u32::try_from(at) {
        Ok(word) => MEncodeError::SfiMetering { word, what },
        Err(_) => MEncodeError::CodeTooLarge,
    }
}

pub(super) fn insert(
    encoded: &mut EncodedMFunc,
    ops: &[MOp],
    inst_word_off: &[u32],
    metering: Metering,
) -> Result<(), MEncodeError> {
    let old = encoded.words.as_slice();
    let entry = metering.entry_words;
    if entry >= old.len()
        || !encoded.reloc_byte_offs.is_empty()
        || !encoded.table_adr_word_idxs.is_empty()
    {
        return Err(refuse(
            entry,
            "metered SFI requires an entry payload and local direct transfers",
        ));
    }
    let bounds = if let Some(block) = metering.bounds_trap {
        let &offset = encoded
            .block_word_off
            .get(block.0 as usize)
            .ok_or_else(|| refuse(entry, "missing metered SFI bounds trap block"))?;
        let at = offset as usize;
        if at >= old.len() {
            return Err(refuse(at, "metered SFI bounds trap outside function"));
        }
        Some(at)
    } else {
        None
    };

    let mut metered = (|| {
        let mut starts = ::alloc::vec![false; old.len()];
        *starts.get_mut(entry).ok_or_else(|| refuse(entry, "missing SFI entry"))? = true;
        for (at, &word) in old.iter().enumerate() {
            let terminal = if let Some((width, shift)) = branch_field(word) {
                let target = branch_target(word, at, old.len(), width, shift)
                    .ok_or_else(|| refuse(at, "metered SFI branch leaves the function"))?;
                if Some(target) == bounds && word & 0xff00_001f == 0x5400_0002 {
                    // The SLH bounds branch must stay adjacent to its CSEL and CSDB.
                    false
                } else {
                    let start = if target == 0 { entry } else { target };
                    *starts
                        .get_mut(start)
                        .ok_or_else(|| refuse(at, "missing SFI branch target"))? = true;
                    true
                }
            } else {
                enc_terminal(word)
            };
            if terminal {
                if let Some(next) = starts.get_mut(at + 1) {
                    *next = true;
                }
            }
        }
        if let Some(bounds) = bounds {
            *starts.get_mut(bounds).ok_or_else(|| refuse(bounds, "missing SFI bounds trap"))? =
                false;
        }

        // SUBS replaces NZCV. A region must define its own flags before consuming them.
        // Walk by final word order because machine block layout can reorder the ops.
        let mut flags = ::alloc::vec![(false, false); old.len()];
        for (op, &offset) in ops.iter().zip(inst_word_off) {
            if op.reads_flags() || op.writes_flags() {
                let at = offset as usize;
                let slot = flags
                    .get_mut(at)
                    .ok_or_else(|| refuse(at, "metered SFI flag access outside function"))?;
                slot.0 |= op.reads_flags();
                slot.1 |= op.writes_flags();
            }
        }
        let mut flags_defined = false;
        for (at, (&(reads, writes), &start)) in flags.iter().zip(starts.iter()).enumerate() {
            if start {
                flags_defined = false;
            }
            if reads && !flags_defined {
                return Err(refuse(at, "metered SFI region reads NZCV from its predecessor"));
            }
            flags_defined |= writes;
        }

        let mut metered = { Vec::with_capacity(old.len()) };
        let words = &mut metered;
        let mut targets = ::alloc::vec::Vec::with_capacity(old.len());
        let mut payload = ::alloc::vec::Vec::with_capacity(old.len());
        let mut guards = ::alloc::vec::Vec::new();
        let fuel = 27u32;
        for (at, &word) in old.iter().enumerate() {
            targets.push(words.len());
            if starts.get(at).copied().ok_or_else(|| refuse(at, "missing SFI region marker"))? {
                let end = starts
                    .iter()
                    .enumerate()
                    .skip(at + 1)
                    .find_map(|(next, &start)| (start || Some(next) == bounds).then_some(next))
                    .unwrap_or(old.len());
                let mut cost = end - if at == entry { 0 } else { at };
                while cost != 0 {
                    let part = cost.min(4095);
                    let imm = crate::scalar::u32_of(part)
                        .ok_or_else(|| refuse(at, "invalid SFI fuel charge"))?;
                    words.push(enc::subs_imm(fuel, fuel, imm, false));
                    guards.push(words.len());
                    words.push(enc::b_cond(enc::Cond::Lo, 0));
                    cost -= part;
                }
            }
            payload.push(words.len());
            words.push(word);
        }
        let trap = words.len();
        words.push(enc::brk(blaze_code::trap::OUT_OF_FUEL));
        for &at in guards.iter() {
            let guard = words.get_mut(at).ok_or_else(|| refuse(at, "missing SFI fuel guard"))?;
            *guard = patch_branch(*guard, at, trap, 19, 5)?;
        }
        for (at, &word) in old.iter().enumerate() {
            if let Some((width, shift)) = branch_field(word) {
                let target = branch_target(word, at, old.len(), width, shift)
                    .ok_or_else(|| refuse(at, "metered SFI branch leaves the function"))?;
                let &from =
                    payload.get(at).ok_or_else(|| refuse(at, "missing SFI branch payload"))?;
                let &to =
                    targets.get(target).ok_or_else(|| refuse(at, "missing SFI target offset"))?;
                let slot = words.get_mut(from).ok_or_else(|| refuse(at, "missing SFI transfer"))?;
                *slot = patch_branch(word, from, to, width, shift)?;
            }
        }

        let byte_offset = |old: u32| {
            let at = (old / 4) as usize;
            if old & 3 != 0 {
                return Err(refuse(at, "misaligned metered SFI note"));
            }
            let &word =
                payload.get(at).ok_or_else(|| refuse(at, "metered SFI note outside function"))?;
            crate::scalar::u32_of(word)
                .and_then(|w| w.checked_mul(4))
                .ok_or_else(|| refuse(at, "metered SFI note offset exceeds 32 bits"))
        };
        for site in encoded.trap_byte_offs.iter_mut() {
            site.byte_off = byte_offset(site.byte_off)?;
        }
        for site in encoded.unwind_byte_offs.iter_mut() {
            site.byte_off = byte_offset(site.byte_off)?;
        }
        for offset in encoded.block_word_off.iter_mut() {
            let at = (*offset) as usize;
            // An empty final block can point just past the original payload.
            let target = if at == old.len() {
                trap
            } else {
                *targets.get(at).ok_or_else(|| refuse(at, "metered SFI block outside function"))?
            };
            *offset = crate::scalar::u32_of(target)
                .ok_or_else(|| refuse(at, "metered SFI block offset exceeds 32 bits"))?;
        }
        Ok(metered)
    })()?;
    // Commit only after verification and let the guard free the original payload.
    core::mem::swap(&mut encoded.words, &mut metered);
    Ok(())
}

fn enc_terminal(word: u32) -> bool {
    word & 0xFFFF_FC1F == 0xD65F_0000 || word & 0xFFE0_001F == 0xD420_0000 || word == 0xD63F_0200
}
