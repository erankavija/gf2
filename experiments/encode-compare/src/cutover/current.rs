//! Current BCH adapter in the declared descending systematic layout.
//! Owning and caller-buffer batch contracts are timed separately, with all
//! preparation outside the measured calls. The allocating `encode_batch` row
//! is an unlike comparison: the external arms allocate nothing in their timed
//! call. `cutover.sh` also builds this adapter as an example with
//! `super::harness`.

use super::harness::{
    digest, Arm, Cell, Config, ConfigurationLabel, Frame, Prepared, Row, Workload,
};
use gf2_coding::bch::dvb_t2::{dvb_t2_bch_code, DvbT2BchCode, FrameSize};
use gf2_coding::bch::{BinaryBchCode, DesignedDistance, LayoutView, SystematicLayout};
use gf2_coding::traits::block::{BatchEncoder, BlockCode, BlockEncoder, GeneratorMatrixAccess};
use gf2_coding::CodeRate;
use gf2_core::field::extension::BinaryPrimeExt;
use gf2_core::field::resources::ResourcePolicy;
use gf2_core::gf2m::Gf2mField;
use gf2_core::{BitMatrix, BitVec};

const LAYOUT: SystematicLayout = SystematicLayout::MessageParityDescending;

/// The current gf2 adapter, labelled with its source identity.
pub struct Gf2 {
    pub revision: String,
}

#[derive(Clone)]
enum Code {
    Primitive(LayoutView<BinaryPrimeExt, BitVec, BitMatrix>),
    Dvb(DvbT2BchCode),
}

fn build(row: &Row) -> Code {
    let code = match row.dvb {
        Some(frame) => {
            let frame = match frame {
                Frame::Short => FrameSize::Short,
                Frame::Normal => FrameSize::Normal,
            };
            Code::Dvb(dvb_t2_bch_code(frame, CodeRate::Rate1_2).expect("a DVB-T2 outer code"))
        }
        None => {
            let field = Gf2mField::new(row.m, row.prim).with_resources(ResourcePolicy::Prepare);
            let extension = BinaryPrimeExt::new(field).expect("a primitive polynomial");
            let distance =
                DesignedDistance::try_from(2 * row.t as u64 + 1).expect("a positive distance");
            let code = BinaryBchCode::primitive_narrow_sense(extension, distance)
                .expect("a narrow-sense code");
            Code::Primitive(LayoutView::new(code, LAYOUT))
        }
    };
    let (n, k) = match &code {
        Code::Primitive(view) => (view.code().n(), view.code().k()),
        Code::Dvb(code) => (code.n(), code.k()),
    };
    assert_eq!(
        (n, k),
        (row.n, row.k),
        "{} has the contract's shape",
        row.name
    );
    code
}

enum Workspace {
    Primitive(<LayoutView<BinaryPrimeExt, BitVec, BitMatrix> as BatchEncoder>::EncodeWorkspace),
    Dvb(<DvbT2BchCode as BatchEncoder>::EncodeWorkspace),
}

struct Encode {
    code: Code,
    workspace: Option<Workspace>,
    messages: Vec<BitVec>,
    codewords: Vec<BitVec>,
}

impl Config for Encode {
    fn label(&self) -> ConfigurationLabel {
        let owner = match self.code {
            Code::Primitive(_) => "LayoutView",
            Code::Dvb(_) => "DvbT2BchCode",
        };
        let entry = if self.workspace.is_some() {
            "encode_batch_into (D-7 counted cell)"
        } else {
            "encode_batch (allocating, unlike comparison)"
        };
        format!("BatchEncoder::{entry} on {owner}").into()
    }

    fn call(&mut self) {
        let messages = std::hint::black_box(&self.messages);
        match (&self.code, &mut self.workspace) {
            (Code::Primitive(code), Some(Workspace::Primitive(workspace))) => code
                .encode_batch_into(messages, workspace, &mut self.codewords)
                .expect("a validated batch"),
            (Code::Dvb(code), Some(Workspace::Dvb(workspace))) => code
                .encode_batch_into(messages, workspace, &mut self.codewords)
                .expect("a validated batch"),
            (Code::Primitive(code), None) => {
                self.codewords = code.encode_batch(messages).expect("a validated batch")
            }
            (Code::Dvb(code), None) => {
                self.codewords = code.encode_batch(messages).expect("a validated batch")
            }
            _ => unreachable!("workspace matches prepared code"),
        }
    }

    fn output_digest(&mut self) -> u64 {
        let bits = self.codewords.first().map_or(0, BitVec::len);
        digest(
            self.codewords.len(),
            bits,
            self.codewords.iter().map(BitVec::words),
        )
    }
}

struct Materialize {
    code: Code,
    matrix: Option<BitMatrix>,
}

impl Config for Materialize {
    fn label(&self) -> ConfigurationLabel {
        match self.code {
            Code::Primitive(_) => "LayoutView::generator_matrix".into(),
            Code::Dvb(_) => "DvbT2BchCode::generator_matrix".into(),
        }
    }

    fn call(&mut self) {
        self.matrix = None;
        self.matrix = Some(
            match &self.code {
                Code::Primitive(view) => view.generator_matrix(),
                Code::Dvb(code) => code.generator_matrix(),
            }
            .expect("a materializable generator"),
        );
    }

    fn output_digest(&mut self) -> u64 {
        let matrix = self.matrix.as_ref().expect("a call before the digest");
        digest(
            matrix.rows(),
            matrix.cols(),
            (0..matrix.rows()).map(|row| matrix.row_words(row)),
        )
    }
}

fn encode_configs(cell: &Cell, messages: &[Vec<u64>]) -> [Encode; 2] {
    let code = build(cell.row);
    let workspace = match &code {
        Code::Primitive(code) => {
            Workspace::Primitive(code.encode_workspace().expect("workspace preparation"))
        }
        Code::Dvb(code) => Workspace::Dvb(code.encode_workspace().expect("workspace preparation")),
    };
    let codewords = vec![BitVec::zeros(cell.row.n); messages.len()];
    let messages: Vec<_> = messages
        .iter()
        .map(|words| BitVec::from_words(words.clone(), cell.row.k))
        .collect();
    [
        Encode {
            code: code.clone(),
            workspace: Some(workspace),
            messages: messages.clone(),
            codewords,
        },
        Encode {
            code,
            workspace: None,
            messages,
            codewords: Vec::new(),
        },
    ]
}

impl Arm for Gf2 {
    fn role(&self) -> &'static str {
        "current"
    }

    fn name(&self) -> String {
        format!("gf2 {}", self.revision)
    }

    fn configs<'a>(&'a self, cell: &Cell, messages: &'a [Vec<u64>]) -> Vec<Prepared<'a>> {
        match cell.workload {
            Workload::W1 => encode_configs(cell, messages)
                .into_iter()
                .map(|config| Ok(Box::new(config) as Box<dyn Config>))
                .collect(),
            Workload::W2 => vec![Ok(Box::new(Materialize {
                code: build(cell.row),
                matrix: None,
            }))],
        }
    }
}

/// Coefficients of the generator polynomial of `row`'s code, index $i$
/// holding the coefficient of $x^i$: the codeword of the message whose only
/// one is its lowest-degree coefficient, read in the descending layout.
///
/// # Panics
///
/// Panics if the row does not build the contract's code.
pub fn generator_coefficients(row: &Row) -> Vec<u8> {
    let mut message = BitVec::zeros(row.k);
    message.set(row.k - 1, true);
    let codeword = match build(row) {
        Code::Primitive(view) => view.encode(&message),
        Code::Dvb(code) => code.encode(&message),
    }
    .expect("a message of length k");
    let r = row.n - row.k;
    (0..=r)
        .map(|degree| u8::from(codeword.get(row.n - 1 - degree)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::super::harness::{messages, BATCHES, ROWS};
    use super::*;

    #[test]
    fn w1_batch_configurations_agree() {
        for row in &ROWS {
            for &batch in BATCHES.iter().take(2) {
                let cell = Cell {
                    workload: Workload::W1,
                    row,
                    batch,
                };
                let input = messages(row, batch);
                let [mut counted, mut allocating] = encode_configs(&cell, &input);
                assert!(
                    counted
                        .label()
                        .as_ref()
                        .contains("encode_batch_into (D-7 counted cell)"),
                    "{}",
                    cell.id()
                );
                assert!(
                    allocating
                        .label()
                        .as_ref()
                        .contains("encode_batch (allocating, unlike comparison)"),
                    "{}",
                    cell.id()
                );

                counted.call();
                allocating.call();
                assert_eq!(counted.codewords, allocating.codewords, "{}", cell.id());

                let bit = !counted.messages[0].get(0);
                counted.messages[0].set(0, bit);
                allocating.messages[0].set(0, bit);
                counted.call();
                allocating.call();
                assert_eq!(counted.codewords, allocating.codewords, "{}", cell.id());
                assert_eq!(counted.codewords[0].get(0), bit, "{}", cell.id());
            }
        }
    }

    #[test]
    fn summary_smoke() {
        let status = std::process::Command::new("python3")
            .arg("-B")
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/cutover/test_summarize.py"
            ))
            .status()
            .expect("run the cutover summary tests");
        assert!(status.success(), "cutover summary tests failed");
    }
}
