mod spectre {
    use blaze_own::Alloc;
    use blaze_own::Erased;
    use blaze_own::cap;
    use blaze_own::testing::TestHeap;

    use crate::{ScratchVecGuard, scratch_vec};
    use crate::aarch64_spectre::{
        BTI_C, CSDB, MSR_SSBS_0, MSR_SSBS_1, SB, emit_csdb_if_enabled, emit_indirect_target_pad,
        emit_slh_csel_barrier, emit_tenant_entry_barrier, emit_tenant_exit_barrier, encode_csel_x,
    };

    fn decode_words<'a>(bytes: &[u8], alloc: Alloc<'a>) -> ScratchVecGuard<'a, u32> {
        assert_eq!(bytes.len() % 4, 0);
        let mut out = scratch_vec(cap::Vec::with_capacity(bytes.len() / 4), alloc);
        for chunk in bytes.chunks_exact(4) {
            out.0.push(u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
        }
        out
    }

    #[test]
    fn spectre_policy_off_is_zero_overhead_and_slh_strict_emit_exact_sequences() {
        use blaze_lir::tenant_cert::SpectrePolicy;

        let heap = Erased::new(TestHeap);
        { let alloc = Alloc::of(&heap);
            // 1. SpectrePolicy::Off emits 0 barrier bytes everywhere.
            let mut off_buf = scratch_vec(cap::Vec::new(), alloc);
            assert_eq!(emit_indirect_target_pad(&mut off_buf.0, SpectrePolicy::Off, alloc), 0);
            assert_eq!(emit_tenant_entry_barrier(&mut off_buf.0, SpectrePolicy::Off, alloc), 0);
            assert_eq!(emit_csdb_if_enabled(&mut off_buf.0, SpectrePolicy::Off, alloc), 0);
            assert_eq!(emit_tenant_exit_barrier(&mut off_buf.0, SpectrePolicy::Off, alloc), 0);
            assert!(off_buf.is_empty(), "SpectrePolicy::Off must emit 0 bytes");

            // 2. SpectrePolicy::Slh emits BTI c + SB at entry, CSEL + CSDB on clamp, 0 SSBS on exit.
            let mut slh_buf = scratch_vec(cap::Vec::new(), alloc);
            assert_eq!(emit_tenant_entry_barrier(&mut slh_buf.0, SpectrePolicy::Slh, alloc), 8);
            assert_eq!(emit_slh_csel_barrier(&mut slh_buf.0, SpectrePolicy::Slh, 0, 1, 31, 3, alloc), 8);
            assert_eq!(emit_tenant_exit_barrier(&mut slh_buf.0, SpectrePolicy::Slh, alloc), 0);
            assert_eq!(
                decode_words(slh_buf.as_slice(), alloc).as_slice(),
                &[BTI_C, SB, encode_csel_x(0, 1, 31, 3), CSDB]
            );

            // 3. SpectrePolicy::Strict emits BTI c + MSR SSBS #0 + SB at entry, CSEL + CSDB on clamp,
            //    and MSR SSBS #1 + SB at exit.
            let mut strict_buf = scratch_vec(cap::Vec::new(), alloc);
            assert_eq!(emit_tenant_entry_barrier(&mut strict_buf.0, SpectrePolicy::Strict, alloc), 12);
            assert_eq!(emit_slh_csel_barrier(&mut strict_buf.0, SpectrePolicy::Strict, 2, 3, 31, 3, alloc), 8);
            assert_eq!(emit_tenant_exit_barrier(&mut strict_buf.0, SpectrePolicy::Strict, alloc), 8);
            assert_eq!(
                decode_words(strict_buf.as_slice(), alloc).as_slice(),
                &[BTI_C, MSR_SSBS_0, SB, encode_csel_x(2, 3, 31, 3), CSDB, MSR_SSBS_1, SB]
            );
        }
    }

}
