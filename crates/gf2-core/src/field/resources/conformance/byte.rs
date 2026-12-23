//! Policy checks specific to one-byte storage.

use super::*;

pub(super) fn case<C: Gf2mWideConfig<1>, R: ResourceMarker>(check: &impl Check) {
    check.run(
        R::POLICY,
        [2, 3].map(Gf2mByte::<C, R>::new),
        |x| u64::from(x.value()),
        Some(ByteBinding),
    );
}

impl<C: Gf2mWideConfig<1>> Family for Gf2mByte<C> {
    fn visit(&self, check: &impl Check) {
        case::<C, Prohibit>(check);
        case::<C, Ordinary>(check);
        case::<C, Prepare>(check);
    }
}

support::fresh_tuning_test!(scalar_products_and_inverses_share_one_worker_binding, {
    type F = Prepared<Gf2mByte<Poly11d>>;
    let x = F::new(2);
    x.prepare_resources();
    assert!(byte_table_bound::<Poly11d>());
    assert_eq!(
        take_table_observations()[ByteRegistry],
        TableCounts {
            build: 1,
            slow: 1,
            published: 1,
            lock: 1,
            ..Default::default()
        }
    );
    let y = Gf2mByte::<Poly11b>::new(3);
    assert_eq!(y * y.inverse().unwrap(), Gf2mByte::one());
    assert_eq!(take_table_observations()[ByteRegistry].published, 1);
    for _ in 0..3 {
        assert_eq!(x * x.inverse().unwrap(), F::one());
        assert_eq!(y * y.inverse().unwrap(), Gf2mByte::one());
        assert!(Wide::from(x).inverse().is_some());
    }
    let counts = take_table_observations();
    assert_eq!(counts[ByteRegistry], TableCounts::default());
    assert_eq!(counts[ByteBinding].local, 15);
});

pub(super) fn worker<C: Gf2mWideConfig<1>, R: ResourceMarker>() {
    let v = Gf2mByte::<C, R>::new;
    let x = v(2);
    let allowed = R::POLICY != ResourcePolicy::Prohibit;
    take_table_observations();
    x.prepare_resources();
    assert_eq!(x * x.inv().unwrap(), v(1));
    let counts = take_table_observations();
    if allowed {
        // The wide worker already bound this modulus.
        assert_eq!(counts[ByteRegistry], TableCounts::default());
        assert_eq!(counts[ByteBinding].local, 3);
    } else {
        assert_eq!(counts, TableObservations::default());
    }
    for n in carrier_families::ORDERS {
        let mut bytes = vec![3; n];
        let values = Gf2mByte::<C, R>::from_byte_slice_mut(&mut bytes);
        let dot = Gf2mByte::try_simd_dot_product(values, values);
        assert_registry_access(allowed);
        let expected = Wide::<ScalarDispatch<C>>::from_u64(3);
        let square = (expected * expected).words()[0] as u8;
        assert_eq!(dot, allowed.then(|| v(if n % 2 == 0 { 0 } else { square })));
        assert_eq!(Gf2mByte::try_simd_scale(values, &v(3)), allowed);
        assert_registry_access(allowed);
        assert_eq!(
            Gf2mByte::as_byte_slice(values),
            vec![if allowed { square } else { 3 }; n]
        );
        let owned = Gf2mByte::<C, R>::from_byte_vec(bytes.clone());
        assert_eq!(Gf2mByte::<C, R>::from_byte_slice(&bytes), owned);
        assert_eq!(Gf2mByte::into_byte_vec(owned), bytes);
    }
    matrix_tables(|i| Gf2mByte::<C, R>::new(i as u8), true);
}

#[test]
fn scalar_dispatch_declines_byte_tables() {
    type F = Prepared<Gf2mByte<ScalarDispatch<Poly11b>>>;
    let x = F::new(3);
    x.prepare_resources();
    assert_eq!(x * x.inv().unwrap(), F::one());
    assert_eq!(take_table_observations(), TableObservations::default());
}
