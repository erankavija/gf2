use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::{env, fs};

use gf2_core::field::select_modulus_for_prime;

#[path = "src/offgrid_config.rs"]
mod offgrid_config;
#[path = "src/offgrid_modulus.rs"]
mod offgrid_modulus;

use offgrid_config::FieldConfig;

macro_rules! fields {
    (ALL { $($variant:ident, $config:ident, $name:literal, $p:literal, $d:literal, $coeffs:tt;)* }) => {
        const FROZEN_NAMES: &[&str] = &[$($name),*];
    };
}
include!("src/frozen_fields.rs");

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-env-changed=GFPN_OFFGRID_CONFIG");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/frozen_fields.rs");
    println!("cargo:rerun-if-changed=src/offgrid_config.rs");
    println!("cargo:rerun-if-changed=src/offgrid_modulus.rs");
    let path = env::var_os("GFPN_OFFGRID_CONFIG")
        .map_or_else(|| PathBuf::from("offgrid.json"), PathBuf::from);
    println!("cargo:rerun-if-changed={}", path.display());
    let bytes = fs::read(&path)?;
    let fields: Vec<FieldConfig> = serde_json::from_slice(&bytes)?;
    if fields.is_empty() {
        return Err("off-grid configuration contains no fields".into());
    }

    let mut bindings = String::new();
    let mut configured_fields = String::new();
    let mut flat = String::new();
    let mut runtime = String::new();
    let mut towers = String::new();
    let mut names = BTreeSet::new();
    for (index, field) in fields.iter().enumerate() {
        let p = field.p;
        let degree = field.degree();
        let name = field.name();
        if !(2..(1 << 63)).contains(&p) || degree == 0 || (p == 2 && !(2..=256).contains(&degree)) {
            return Err(format!("unsupported off-grid field {name}").into());
        }
        if FROZEN_NAMES.contains(&name.as_str()) || !names.insert(name.clone()) {
            return Err(format!("duplicate off-grid field {name}").into());
        }
        let selected = if field.tower {
            offgrid_modulus::tower(p)?.filter(|_| degree == 6)
        } else {
            Some(select_modulus_for_prime(p, degree)?)
        };
        if selected.as_ref() != Some(&field.modulus) {
            return Err(
                format!("off-grid modulus for {name} differs from selection {selected:?}").into(),
            );
        }
        writeln!(configured_fields, "Field::OffGrid(OffGridField({index})),")?;

        if p == 2 {
            let mut words = vec![0u64; degree.div_ceil(64)];
            for (bit, &coefficient) in field.modulus[..degree].iter().enumerate() {
                words[bit / 64] |= coefficient << (bit % 64);
            }
            let count = words.len();
            writeln!(
                bindings,
                "struct Config{index};
impl gf2_core::gf2m::Gf2mWideConfig<{count}> for Config{index} {{
    const M: usize = {degree};
    const MODULUS: [u64; {count}] = {words:?};
}}"
            )?;
            writeln!(
                flat,
                "{index} => task.run::<gf2_core::gf2m::Gf2mWide<{count}, Config{index}>>(),"
            )?;
        } else if degree == 1 {
            writeln!(flat, "{index} => task.run::<Fp<{p}>>(),")?;
        } else {
            let coefficients = field.modulus[..degree]
                .iter()
                .map(|c| format!("Fp::new({c})"))
                .collect::<Vec<_>>()
                .join(", ");
            writeln!(
                bindings,
                "struct Config{index};
impl ConstQuotientConfig<{degree}> for Config{index} {{
    type BaseField = Fp<{p}>;
    const MODULUS: [Fp<{p}>; {degree}] = [{coefficients}];
}}"
            )?;
            writeln!(
                flat,
                "        {index} => {{
            certify::<{degree}, Config{index}>()?;
            task.run_panel::<ConstQuotient<{degree}, Config{index}>>()
        }},"
            )?;
            writeln!(
                runtime,
                "        Field::OffGrid(OffGridField({index})) => task.run_with(
            gf2_core::field::FieldExtension::ext_zero(&ConstQuotient::<{degree}, Config{index}>::runtime_field()?),
        ),"
            )?;
        }
        if field.tower {
            let alpha = p - field.modulus[0];
            writeln!(
                towers,
                "        Field::OffGrid(OffGridField({index})) => run_tower::<{p}, {alpha}, Config{index}, T>(task),"
            )?;
        }
    }

    writeln!(
        bindings,
        "const CONFIGURED_FIELDS: &[Field] = &[\n{configured_fields}];"
    )?;
    writeln!(
        bindings,
        "fn dispatch_configured<T: FieldTask>(field: OffGridField, task: T) -> Result<T::Output> {{
    match field.0 {{
{flat}        _ => unreachable!(\"configured field index\"),
    }}
}}"
    )?;
    let task = if runtime.is_empty() { "_task" } else { "task" };
    writeln!(
        bindings,
        "pub(crate) fn dispatch_runtime_quotient<T: RuntimeFieldTask>(field: Field, {task}: T) -> Result<T::Output> {{
    match field {{
{runtime}        _ => unreachable!(\"configured odd-characteristic field\"),
    }}
}}"
    )?;
    let task = if towers.is_empty() { "_task" } else { "task" };
    writeln!(
        bindings,
        "pub(crate) fn dispatch_tower<T: FieldTask>(field: Field, {task}: T) -> Result<T::Output> {{
    match field {{
{towers}        _ => Err(\"field has no tower carrier\".into()),
    }}
}}"
    )?;

    let out = PathBuf::from(env::var_os("OUT_DIR").ok_or("missing OUT_DIR")?);
    fs::write(out.join("offgrid.json"), bytes)?;
    fs::write(out.join("offgrid.rs"), bindings)?;
    Ok(())
}
