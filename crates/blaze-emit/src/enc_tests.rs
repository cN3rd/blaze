mod spectre {

    use crate::aarch64_spectre::{
        BTI_C, CSDB, MSR_SSBS_0, MSR_SSBS_1, SB, emit_csdb_if_enabled, emit_indirect_target_pad,
        emit_slh_csel_barrier, emit_tenant_entry_barrier, emit_tenant_exit_barrier, encode_csel_x,
    };

    fn decode_words(bytes: &[u8]) -> alloc::vec::Vec<u32> {
        assert_eq!(bytes.len() % 4, 0);
        let mut out = alloc::vec::Vec::with_capacity(bytes.len() / 4);
        for chunk in bytes.chunks_exact(4) {
            out.push(u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
        }
        out
    }

    #[test]
    fn spectre_policy_off_is_zero_overhead_and_slh_strict_emit_exact_sequences() {
        use blaze_lir::tenant_cert::SpectrePolicy;

        {
            // 1. SpectrePolicy::Off emits 0 barrier bytes everywhere.
            let mut off_buf = alloc::vec::Vec::new();
            assert_eq!(emit_indirect_target_pad(&mut off_buf, SpectrePolicy::Off), 0);
            assert_eq!(emit_tenant_entry_barrier(&mut off_buf, SpectrePolicy::Off), 0);
            assert_eq!(emit_csdb_if_enabled(&mut off_buf, SpectrePolicy::Off), 0);
            assert_eq!(emit_tenant_exit_barrier(&mut off_buf, SpectrePolicy::Off), 0);
            assert!(off_buf.is_empty(), "SpectrePolicy::Off must emit 0 bytes");

            // 2. SpectrePolicy::Slh emits BTI c + SB at entry, CSEL + CSDB on clamp, 0 SSBS on exit.
            let mut slh_buf = alloc::vec::Vec::new();
            assert_eq!(emit_tenant_entry_barrier(&mut slh_buf, SpectrePolicy::Slh), 8);
            assert_eq!(emit_slh_csel_barrier(&mut slh_buf, SpectrePolicy::Slh, 0, 1, 31, 3), 8);
            assert_eq!(emit_tenant_exit_barrier(&mut slh_buf, SpectrePolicy::Slh), 0);
            assert_eq!(
                decode_words(slh_buf.as_slice()).as_slice(),
                &[BTI_C, SB, encode_csel_x(0, 1, 31, 3), CSDB]
            );

            // 3. SpectrePolicy::Strict emits BTI c + MSR SSBS #0 + SB at entry, CSEL + CSDB on clamp,
            //    and MSR SSBS #1 + SB at exit.
            let mut strict_buf = alloc::vec::Vec::new();
            assert_eq!(emit_tenant_entry_barrier(&mut strict_buf, SpectrePolicy::Strict), 12);
            assert_eq!(
                emit_slh_csel_barrier(&mut strict_buf, SpectrePolicy::Strict, 2, 3, 31, 3),
                8
            );
            assert_eq!(emit_tenant_exit_barrier(&mut strict_buf, SpectrePolicy::Strict), 8);
            assert_eq!(
                decode_words(strict_buf.as_slice()).as_slice(),
                &[BTI_C, MSR_SSBS_0, SB, encode_csel_x(2, 3, 31, 3), CSDB, MSR_SSBS_1, SB]
            );
        }
    }
}
