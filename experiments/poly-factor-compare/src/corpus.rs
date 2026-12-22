use std::hint::black_box;
use std::time::{Duration, Instant};

use gf2_core::field::{factor, prove_irreducible, FieldIdentity, FieldPoly};
use gf2_core::gf2m::{Gf256, Gf2mField_, Gf2mWide, Gf2mWideConfig, Poly11d};
use gf2_core::gfp::Fp;
use gf2_core::primitive_polys::PrimitivePolynomialDatabase;
use gf2_core::rng::splitmix64;
use serde::{Deserialize, Serialize};

use crate::{measure, Result};

pub const SEEDS: [u64; 4] = {
    let base = 0x12a3_c312_0000_0000;
    [base, base + 1, base + 2, base + 3]
};

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
enum Family {
    Dense,
    Equal,
    Repeated,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Cell {
    p: u64,
    pub m: usize,
    modulus: u64,
    degree: usize,
    family: Family,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub enum Carrier {
    Fp,
    Byte,
    U64,
    U64Tables,
    U128,
    U128Tables,
    Wide,
    U16,
    U16Tables,
    U32,
    U32Tables,
}

impl Carrier {
    pub fn arm(self) -> String {
        format!("gf2-{self:?}")
    }
}

// Wide carriers require a const modulus. Check the presentation against the
// runtime field before importing the corpus.
struct Wide<const M: usize, const TAIL: u64>;
impl<const M: usize, const TAIL: u64> Gf2mWideConfig<1> for Wide<M, TAIL> {
    const M: usize = M;
    const MODULUS: [u64; 1] = [TAIL];
}

impl Cell {
    pub fn parse(field: &str, degree: &str, family: &str) -> Result<Self> {
        let (p, m) = match field {
            "2^8" | "2^16" | "2^32" => (2, field[2..].parse()?),
            "7" | "65537" | "2147483647" => (field.parse()?, 1),
            _ => return Err("unsupported coefficient field".into()),
        };
        let degree = degree.parse()?;
        let family = match (degree, family) {
            (16 | 63 | 64 | 65 | 256 | 512, "dense") => Family::Dense,
            (16 | 64 | 256 | 512, "equal") => Family::Equal,
            (16 | 64 | 256 | 512, "repeated") => Family::Repeated,
            _ => return Err("unsupported degree/family".into()),
        };
        let modulus = if m == 1 {
            0
        } else {
            PrimitivePolynomialDatabase::standard(m).unwrap()
        };
        Ok(Self {
            p,
            m,
            modulus,
            degree,
            family,
        })
    }

    pub fn timed(self) -> bool {
        !matches!(self.degree, 63 | 65)
    }

    pub fn carriers(self) -> Vec<Carrier> {
        use Carrier::*;
        match self.m {
            1 => vec![Fp],
            8 => vec![
                U64, U128, U64Tables, U128Tables, Wide, Byte, U16, U16Tables, U32, U32Tables,
            ],
            16 => vec![U64, U128, U64Tables, U128Tables, Wide, U32, U32Tables],
            32 => vec![U64, U128, Wide],
            _ => unreachable!(),
        }
    }

    /// The arm a caller gets without selecting a representation: `Fp` is the
    /// only `u64`-characteristic prime carrier, and `Gf2mField`, `Gf2mPoly` and
    /// the `gf256`/`gf65536` constructors name `u64` storage without tables.
    pub fn default_route(self) -> String {
        let carrier = if self.m == 1 {
            Carrier::Fp
        } else {
            Carrier::U64
        };
        carrier.arm()
    }

    fn header(self) -> Vec<u8> {
        [self.p, self.m as u64, self.modulus, self.degree as u64]
            .into_iter()
            .flat_map(u64::to_le_bytes)
            .collect()
    }

    pub fn inputs(self) -> Vec<u8> {
        let mut out = self.header();
        match self.p {
            2 => self.fill(
                Gf2mField_::<u64>::new(self.m, self.modulus).zero(),
                &mut out,
            ),
            7 => self.fill(Fp::<7>::new(0), &mut out),
            65537 => self.fill(Fp::<65537>::new(0), &mut out),
            2147483647 => self.fill(Fp::<2147483647>::new(0), &mut out),
            _ => unreachable!(),
        }
        out
    }

    fn fill<F: FieldIdentity>(self, witness: F, out: &mut Vec<u8>) {
        for seed in SEEDS {
            let input = generate(self, witness.clone(), seed);
            assert_eq!(input.len(), self.degree + 1);
            out.extend(coords(input.iter()).into_iter().flat_map(u64::to_le_bytes));
        }
    }

    pub fn run(self, carrier: Carrier, inputs: &[u8], timed: bool) -> Result<Vec<u8>> {
        let runtime = || Gf2mField_::<u64>::new(self.m, self.modulus);
        let wide_word = || Gf2mField_::<u128>::new(self.m, self.modulus.into());
        let data = inputs
            .strip_prefix(self.header().as_slice())
            .ok_or("wrong corpus header")?;
        macro_rules! run {
            ($witness:expr) => {{
                let witness = $witness;
                if self.m != 1 && witness.field_id() != runtime().zero().field_id() {
                    return Err("wrong binary presentation".into());
                }
                self.evaluate(witness, data, timed)
            }};
        }
        match carrier {
            Carrier::Fp => match self.p {
                7 => run!(Fp::<7>::new(0)),
                65537 => run!(Fp::<65537>::new(0)),
                2147483647 => run!(Fp::<2147483647>::new(0)),
                _ => Err("expected prime field".into()),
            },
            Carrier::Byte => run!(Gf256::<Poly11d>::new(0)),
            Carrier::U16 | Carrier::U16Tables => {
                let field = Gf2mField_::<u16>::new(self.m, self.modulus.try_into()?);
                let field = if matches!(carrier, Carrier::U16Tables) {
                    field.with_tables()
                } else {
                    field
                };
                run!(field.zero())
            }
            Carrier::U32 | Carrier::U32Tables => {
                let field = Gf2mField_::<u32>::new(self.m, self.modulus.try_into()?);
                let field = if matches!(carrier, Carrier::U32Tables) {
                    field.with_tables()
                } else {
                    field
                };
                run!(field.zero())
            }
            Carrier::U64 => run!(runtime().zero()),
            Carrier::U64Tables => run!(runtime().with_tables().zero()),
            Carrier::U128 => run!(wide_word().zero()),
            Carrier::U128Tables => run!(wide_word().with_tables().zero()),
            Carrier::Wide => match self.m {
                8 => run!(Gf2mWide::<1, Poly11d>::from_u64(0)),
                16 => run!(Gf2mWide::<1, Wide<16, 0x2d>>::from_u64(0)),
                32 => run!(Gf2mWide::<1, Wide<32, 0x8299>>::from_u64(0)),
                _ => Err("expected binary field".into()),
            },
        }
    }

    fn evaluate<F: FieldIdentity>(self, witness: F, data: &[u8], timed: bool) -> Result<Vec<u8>> {
        let stride = (self.degree + 1) * self.m * 8;
        if data.len() != stride * SEEDS.len() {
            return Err("incomplete corpus".into());
        }
        let mut inputs = Vec::new();
        for bytes in data.chunks_exact(stride) {
            let mut coefficients = Vec::new();
            for element in bytes.chunks_exact(self.m * 8) {
                let digits: Vec<_> = element
                    .as_chunks::<8>()
                    .0
                    .iter()
                    .copied()
                    .map(u64::from_le_bytes)
                    .collect();
                coefficients.push(witness.from_prime_coords(&digits)?);
            }
            inputs.push(FieldPoly::new(coefficients));
        }
        if timed {
            return measure::batch(&inputs);
        }

        let mut out = Vec::new();
        let mut elapsed = Duration::ZERO;
        for input in inputs {
            let start = Instant::now();
            let result = black_box(factor(black_box(&input))?);
            elapsed += start.elapsed();
            if input.leading_coeff() != Some(&result.unit) {
                return Err("wrong leading unit".into());
            }
            let mut product = FieldPoly::constant(result.unit.clone());
            out.extend(coords([&result.unit]));
            out.push(result.factors.len() as u64);
            let mut previous = None;
            for term in result.factors {
                let f = term.polynomial;
                let key = (f.len(), coords(f.iter()));
                if f.len() < 2
                    || !f.leading_coeff().unwrap().is_one()
                    || previous.is_some_and(|last| last >= key)
                    || prove_irreducible(&f, &witness).is_err()
                {
                    return Err("invalid or unordered factor".into());
                }
                out.extend([f.len() as u64, term.multiplicity.get() as u64]);
                out.extend_from_slice(&key.1);
                previous = Some(key);
                for _ in 0..term.multiplicity.get() {
                    product = &product * &f;
                }
            }
            if input != product {
                return Err("failed reconstruction".into());
            }
        }
        out.push(elapsed.as_nanos() as u64);
        Ok(out.into_iter().flat_map(u64::to_le_bytes).collect())
    }
}

fn coords<'a, F: FieldIdentity>(elements: impl IntoIterator<Item = &'a F>) -> Vec<u64> {
    let mut result = Vec::new();
    let mut digits = Vec::new();
    for x in elements {
        x.write_prime_coords(&mut digits);
        result.extend_from_slice(&digits);
    }
    result
}

pub fn generate<F: FieldIdentity>(cell: Cell, witness: F, mut seed: u64) -> FieldPoly<F> {
    let mut draw = || {
        let digits: Vec<_> = (0..cell.m)
            .map(|_| loop {
                let word = splitmix64(&mut seed);
                if word >= cell.p.wrapping_neg() % cell.p {
                    break word % cell.p;
                }
            })
            .collect();
        witness.from_prime_coords(&digits).unwrap()
    };
    let mut candidate = |n| {
        let mut coefficients: Vec<_> = (0..n).map(|_| draw()).collect();
        coefficients.push(witness.one_like());
        FieldPoly::new(coefficients)
    };
    let mut plan = match cell.family {
        Family::Dense => return candidate(cell.degree),
        Family::Equal => Vec::new(),
        Family::Repeated => vec![(1, 2), (1, 3), (1, 4)],
    };
    if matches!(cell.family, Family::Repeated) && cell.p == 7 {
        plan.push((1, 7));
    }
    let remaining = cell.degree - plan.iter().map(|(_, e)| *e).sum::<usize>();
    if remaining % 2 == 1 {
        plan.push((3, 1));
    }
    plan.extend(std::iter::repeat_n((4, 1), remaining / 4));
    let mut product = FieldPoly::constant(witness.one_like());
    let mut factors = Vec::new();
    for (degree, power) in plan {
        loop {
            let f = candidate(degree);
            if !factors.contains(&f) && prove_irreducible(&f, &witness).is_ok() {
                for _ in 0..power {
                    product = &product * &f;
                }
                factors.push(f);
                break;
            }
        }
    }
    if matches!(cell.family, Family::Repeated) {
        loop {
            let unit = draw();
            if !unit.is_zero() && !unit.is_one() {
                product.scale(&unit);
                break;
            }
        }
    }
    product
}

#[cfg(test)]
mod tests {
    use super::*;
    use gf2_core::gf2m::{Gf2mField, Gf2mPoly};

    #[test]
    fn the_default_route_is_the_unselected_library_representation() {
        for (field, library) in [("2^8", Gf2mField::gf256()), ("2^16", Gf2mField::gf65536())] {
            let cell = Cell::parse(field, "16", "dense").unwrap();
            assert!(!library.has_tables());
            let polynomial: Gf2mPoly = FieldPoly::constant(library.zero());
            assert_eq!(polynomial.len(), 0);
            let runtime = Gf2mField_::<u64>::new(cell.m, cell.modulus);
            assert_eq!(library, runtime);
        }
        for (field, name) in [
            ("2^8", "gf2-U64"),
            ("2^16", "gf2-U64"),
            ("2^32", "gf2-U64"),
            ("7", "gf2-Fp"),
            ("65537", "gf2-Fp"),
            ("2147483647", "gf2-Fp"),
        ] {
            let cell = Cell::parse(field, "16", "dense").unwrap();
            assert_eq!(cell.default_route(), name);
            assert!(cell.carriers().iter().any(|c| c.arm() == name));
        }
    }

    #[test]
    fn narrow_runtime_carriers_follow_supported_degrees() {
        for field in ["2^8", "2^16", "2^32"] {
            let cell = Cell::parse(field, "16", "dense").unwrap();
            let names: Vec<_> = cell
                .carriers()
                .into_iter()
                .map(|carrier| format!("{carrier:?}"))
                .collect();
            for (name, max_degree) in [
                ("U16", Gf2mField_::<u16>::MAX_DEGREE),
                ("U32", Gf2mField_::<u32>::MAX_DEGREE),
            ] {
                let eligible = cell.m <= max_degree;
                assert_eq!(names.iter().any(|arm| arm == name), eligible, "{field}");
                assert_eq!(
                    names.contains(&format!("{name}Tables")),
                    eligible && cell.m <= 16,
                    "{field} {name}Tables"
                );
            }
        }
    }
}
