//! Computes the permanent of a matrix over `F_3` with the packed bipedal
//! algorithm and checks it against the reference expansion.

use gf2_algebra::packed::Bipedal3Matrix;
use gf2_algebra::permanent::{permanent_bipedal3, permanent_mod3_reference};
use gf2_core::gfp::Fp;

fn main() {
    let n = 10;
    let entries: Vec<Fp<3>> = (0..n)
        .flat_map(|i| (0..n).map(move |j| Fp::new(((i + 2 * j) ^ (i * j)) as u64 % 3)))
        .collect();
    let matrix = Bipedal3Matrix::from_row_major(&entries, n, n);

    let packed = permanent_bipedal3(&matrix);
    let reference = permanent_mod3_reference(&entries, n);
    assert_eq!(packed, reference);

    println!(
        "permanent over F_3 of the {n}x{n} matrix: {}",
        packed.value()
    );
}
