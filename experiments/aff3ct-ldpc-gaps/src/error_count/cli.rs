//! Shared argument handling for the two error counters.

use super::{
    check_clearance, invalid, summary, CodeFrames, Manifest, PointSpec, Settings, Side, Stage,
};
use crate::comparison_code::ComparisonCode;
use experiments_common::RepositoryRoot;
use gf2_coding::modem::awgn_link::unit_energy_sigma_sq_from_eb_n0_db;
use gf2_coding::EbN0Db;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::str::FromStr;
use std::time::Instant;

const USAGE: &str = "usage: run DIR CODE KIND SIMD PRECISION WORKERS BATCH SEED FRAME_CEILING CORE_HOUR_CEILING BATCH_CORE_HOURS STAGE POINT EBN0_DB FRAMES [STATE] | summary DIR LEVEL";

pub struct Request {
    pub directory: PathBuf,
    pub code: ComparisonCode,
    pub settings: Settings,
    pub point: PointSpec,
}

impl Request {
    pub(super) fn parse(side: Side, args: &[String]) -> io::Result<Self> {
        let [directory, code, kind, simd, precision, workers, batch, seed, frames_limit, hours_limit, reserve, stage, point, ebn0, frames, state @ ..] =
            args
        else {
            return Err(invalid(USAGE));
        };
        let code = ComparisonCode::parse(code).map_err(invalid)?;
        let stage = match stage.as_str() {
            "calibration" => Stage::Calibration,
            "qualification" => Stage::Qualification,
            "development" => Stage::Development,
            _ => {
                return Err(invalid(
                    "stage is calibration, qualification or development",
                ))
            }
        };
        let words = [kind.clone(), simd.clone(), precision.clone()];
        match state {
            [path] => check_clearance(Path::new(path), stage, side, code.name(), &words)?,
            [] if stage == Stage::Development => {}
            _ => {
                return Err(invalid(
                    "calibration and qualification require the timing harness STATE",
                ))
            }
        }
        let call_batch = number(batch, "BATCH")?;
        let settings = Settings {
            side,
            code: code.stream_code(),
            words,
            observed: serde_json::Value::Null,
            workers: number(workers, "WORKERS")?,
            call_batch,
            wave: if side == Side::Aff3ct { call_batch } else { 1 },
            seed: number(seed, "SEED")?,
            frame_ceiling: number(frames_limit, "FRAME_CEILING")?,
            core_hour_ceiling: number(hours_limit, "CORE_HOUR_CEILING")?,
            batch_core_hours: number(reserve, "BATCH_CORE_HOURS")?,
        };
        let point = PointSpec {
            stage,
            point: number(point, "POINT")?,
            ebn0_db: number(ebn0, "EBN0_DB")?,
            frames: number(frames, "FRAMES")?,
        };
        settings.validate()?;
        point.validate(&settings)?;
        Ok(Self {
            directory: directory.into(),
            code,
            settings,
            point,
        })
    }

    pub fn source(&self) -> io::Result<CodeFrames> {
        let code = self.settings.code.build();
        let variance =
            unit_energy_sigma_sq_from_eb_n0_db(1, code.rate(), EbN0Db(self.point.ebn0_db));
        if !super::positive(variance) {
            return Err(invalid("Eb/N0 yields an invalid channel noise variance"));
        }
        Ok(CodeFrames::new(code))
    }

    pub fn manifest(&self) -> io::Result<Manifest> {
        let root = RepositoryRoot::containing(&std::env::current_dir()?)?;
        Manifest::observe(self.settings.clone(), &root)
    }
}

fn number<T: FromStr>(text: &str, name: &str) -> io::Result<T> {
    text.parse()
        .map_err(|_| invalid(format!("invalid {name}: {text}")))
}

pub fn main_with(
    name: &str,
    side: Side,
    count: impl FnOnce(Request, &Instant) -> io::Result<super::Count>,
) -> ExitCode {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let result = match args.as_slice() {
        [command, rest @ ..] if command == "run" => {
            let clock = Instant::now();
            Request::parse(side, rest).and_then(|request| {
                let key = request.point.key();
                let result = count(request, &clock)?;
                let progress = serde_json::json!({
                    "complete": result.points.iter().find(|p| p.spec.key() == key)
                        .is_some_and(|p| p.frames(result.wave) == p.spec.frames),
                    "stop": result.stop,
                    "charged_frames": result.charged_frames,
                    "charged_core_hours": result.charged_seconds / 3600.0,
                });
                writeln!(io::stdout().lock(), "{progress}")
            })
        }
        [command, directory, level] if command == "summary" => {
            number(level, "LEVEL").and_then(|level| {
                let mut out = io::stdout().lock();
                for row in summary(Path::new(directory), level)? {
                    serde_json::to_writer(&mut out, &row)?;
                    writeln!(&mut out)?;
                }
                Ok(())
            })
        }
        _ => Err(invalid(USAGE)),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{name}: {error}");
            ExitCode::FAILURE
        }
    }
}
