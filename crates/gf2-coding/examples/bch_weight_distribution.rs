//! Recover the weight distribution of BCH(63, 45) from its dual.

pub(crate) fn main() -> Result<(), Box<dyn std::error::Error>> {
    use gf2_coding::bch::{BinaryBchCode, DesignedDistance};
    use gf2_coding::traits::block::ParityCheckMatrixAccess;
    use gf2_coding::weight::{macwilliams, weight_distribution};

    let distance = DesignedDistance::try_from(7)?;
    let code = BinaryBchCode::<u64>::primitive_narrow_sense_auto(6, distance)?;
    let dual = weight_distribution(&code.parity_check_matrix()?);
    let counts = macwilliams(&dual)?;
    let d_min = (1..=code.n()).find(|&w| counts[w] > 0);
    assert_eq!(d_min, Some(7));
    Ok(())
}
