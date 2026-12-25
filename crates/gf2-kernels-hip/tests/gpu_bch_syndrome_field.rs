//! Field-level GPU/CPU equivalence for the batch BCH syndrome evaluator. The
//! arithmetic is exact GF(2^m), so comparisons use zero tolerance.

#![cfg(feature = "hip")]

use gf2_core::field::resources::ResourcePolicy;
use gf2_core::field::FieldPoly;
use gf2_core::gf2m::{Gf2mField, Gf2mPoly};
use gf2_kernels_hip::host::DeviceId;
use gf2_kernels_hip::launch_bch_syndrome::{BchFieldTables, GpuBchSyndrome};

/// GF(2^4) with the standard primitive polynomial x^4 + x + 1 (`0b10011`).
fn gf16() -> Gf2mField {
    Gf2mField::new(4, 0b10011).with_resources(ResourcePolicy::Prepare)
}

fn tables_from(field: &Gf2mField) -> BchFieldTables {
    BchFieldTables::new(
        field.extension_degree(),
        field.exp_table().expect("tables").to_vec(),
        field.log_table().expect("tables").to_vec(),
    )
}

/// The `α^1..α^(2t)` evaluation points for `field`, as u16 values.
fn eval_points(field: &Gf2mField, two_t: usize) -> Vec<u16> {
    let alpha = field.primitive_element().expect("primitive element");
    let mut pts = Vec::with_capacity(two_t);
    let mut ap = alpha.clone();
    for _ in 0..two_t {
        pts.push(ap.value() as u16);
        ap = &ap * &alpha;
    }
    pts
}

#[test]
fn test_gpu_uploaded_tables_equal_cpu_for_dvb_fields() {
    // GF(2^14) (DVB-T2 Short) and GF(2^16) (DVB-T2 Normal) primitive polys
    // (`@/citation/Etsi2015`).
    for &(m, poly) in &[
        (14usize, 0b100000000101011u64),
        (16usize, 0b10000000000101101u64),
    ] {
        let field = Gf2mField::new(m, poly).with_resources(ResourcePolicy::Prepare);
        let tables = tables_from(&field);
        assert_eq!(tables.exp(), field.exp_table().unwrap());
        assert_eq!(tables.log(), field.log_table().unwrap());
        assert_eq!(tables.order(), (1u32 << m) - 1);
        // An evaluator build uploads the full-size tables to the device.
        let two_t = 24usize;
        let pts = eval_points(&field, two_t);
        let n = 100usize;
        let ev =
            GpuBchSyndrome::new(&tables, &pts, n, 4, DeviceId::default()).expect("build evaluator");
        let words_per_frame = n.div_ceil(64);
        let out = ev
            .evaluate_batch(&vec![0u64; words_per_frame], 1)
            .expect("evaluate");
        assert_eq!(
            out,
            vec![0u16; two_t],
            "all-zero frame must give zero syndromes (m={m})"
        );
    }
}

#[test]
fn test_gpu_bch15_horner_fixture_matches_cpu_and_hand() {
    let field = gf16();
    let tables = tables_from(&field);
    let two_t = 4usize; // t = 2
    let pts = eval_points(&field, two_t);
    let n = 15usize;

    let set_indices = [0usize, 1, 4, 7, 14];
    let mut coeffs: Vec<u16> = vec![0; n];
    for &d in &set_indices {
        coeffs[d] = 1;
    }

    let cpu_poly: Gf2mPoly = FieldPoly::new(
        coeffs
            .iter()
            .map(|&c| field.element(c as u64))
            .collect::<Vec<_>>(),
    );
    let cpu: Vec<u16> = pts
        .iter()
        .map(|&p| cpu_poly.eval(&field.element(p as u64)).value() as u16)
        .collect();

    // Hand value for the FIRST point (α^1 = 2): evaluate
    // p(α) = α^14 + α^7 + α^4 + α + 1 directly via the exp table.
    // In GF(2^4) with x^4+x+1, exp[i] = α^i. Sum (XOR) the monomials.
    let exp = field.exp_table().unwrap();
    let hand_s1 = exp[14] ^ exp[7] ^ exp[4] ^ exp[1] ^ exp[0];
    assert_eq!(
        cpu[0], hand_s1,
        "CPU S1 {} != hand-derived {hand_s1}",
        cpu[0]
    );

    let mut stream = vec![0u64; n.div_ceil(64)];
    for &d in &set_indices {
        stream[d >> 6] |= 1u64 << (d & 63);
    }

    // An odd point count is as valid as the `2t` of a narrow-sense code.
    for points in [two_t, two_t - 1] {
        let ev = GpuBchSyndrome::new(&tables, &pts[..points], n, 4, DeviceId::default())
            .expect("build evaluator");
        let gpu = ev.evaluate_batch(&stream, 1).expect("evaluate");

        assert_eq!(gpu, cpu[..points], "GPU syndromes must equal CPU oracle");
        assert_eq!(gpu[0], hand_s1, "GPU S1 must equal hand-derived value");
    }
}
