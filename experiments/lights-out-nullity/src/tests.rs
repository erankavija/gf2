use std::io::Cursor;

use gf2_core::{alg::rref::rref, BitMatrix};

use super::{bfile_rows, is_wieferich, nullity};

#[test]
fn packed_nullity_agrees_with_grid_elimination() {
    for n in 0..=65 {
        let cells = n * n;
        let mut toggles = BitMatrix::zeros(cells, cells);
        for cell in 0..cells {
            toggles.set(cell, cell, true);
            for neighbor in [
                (cell % n > 0).then(|| cell - 1),
                (cell / n > 0).then(|| cell - n),
            ]
            .into_iter()
            .flatten()
            {
                toggles.set(cell, neighbor, true);
                toggles.set(neighbor, cell, true);
            }
        }
        assert_eq!(nullity(n), cells - rref(&toggles, false).rank, "n = {n}");
    }
}

#[test]
fn published_a159257_values() {
    // Boyles [@/citation/Boyles2022] and OEIS A159257 [@/citation/Oeis2026a].
    for (n, expected) in [(4, 4), (5, 2), (56, 0), (3248, 36)] {
        assert_eq!(nullity(n), expected, "n = {n}");
    }
}

#[test]
fn bfile_requires_complete_ordered_coverage() {
    let rows = |source| bfile_rows(Cursor::new(source), 2, 4);
    assert_eq!(
        rows("# A159257\n1 0\n2 0\n\n3 0\n4 4 # published\n5 2\n").unwrap(),
        [(2, 0), (3, 0), (4, 4)]
    );
    assert!(rows("2 0\n4 4\n").is_err());
    assert!(rows("2 0\n3 0\n3 0\n4 4\n").is_err());
    assert!(rows("2 0\n3 0\n").is_err());
    assert!(rows("2 0\n3 0\n4 bad\n").is_err());
}

#[test]
fn wieferich_classification_uses_the_modular_condition() {
    assert!(is_wieferich(1093));
    assert!(is_wieferich(3511));
    assert!(!is_wieferich(1091));
    assert!(!is_wieferich(3517));
}
