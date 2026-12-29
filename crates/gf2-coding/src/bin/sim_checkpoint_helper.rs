//! Helper binary for the interrupt-and-resume tests in
//! `tests/sim_resume_after_interrupt.rs`: runs a seeded Hamming(7,4)/OrbGrand
//! BPSK-AWGN sweep over three SNR points that checkpoints into the directory
//! given as its first argument. SIGINT sets the sweep's interrupt token;
//! `--interrupt-in-point <i>` sets it from another thread during the third
//! frame of point `i`. `--no-heartbeat` drops the within-point heartbeat. It
//! exits 0 after a complete run, 1 when interrupted, and 2 on a usage or checkpoint
//! error or without the `sim-observability` feature; a rerun with the same directory
//! resumes.

fn main() {
    #[cfg(feature = "sim-observability")]
    {
        use gf2_coding::grand::OrbGrand;
        use gf2_coding::linear::LinearBlockCode;
        use gf2_coding::simulation::{
            BpskAwgnChannel, ChannelModel, LinkIdentity, SimulationConfig, SimulationError,
            SimulationRunner,
        };
        use gf2_coding::{EbN0Db, Llr};
        use gf2_core::BitVec;
        use std::path::PathBuf;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::mpsc::{Receiver, Sender};
        use std::sync::{Arc, Mutex};

        /// The frame of the interrupt point at which the token is set.
        const INTERRUPT_FRAME: usize = 3;

        /// A thread outside the sweep sets the token on request; the
        /// requesting frame waits for that, so the token is set while the
        /// point runs.
        struct InterruptTrigger {
            eb_n0_db: EbN0Db,
            frames: AtomicUsize,
            request: Mutex<Sender<()>>,
            done: Mutex<Receiver<()>>,
        }

        struct InterruptingChannel {
            trigger: Option<InterruptTrigger>,
        }
        impl ChannelModel for InterruptingChannel {
            fn transmit_and_demodulate<R: rand::Rng>(
                &self,
                bits: &BitVec,
                eb_n0_db: EbN0Db,
                rate: f64,
                rng: &mut R,
            ) -> Vec<Llr> {
                if let Some(t) = self.trigger.as_ref().filter(|t| t.eb_n0_db == eb_n0_db) {
                    if t.frames.fetch_add(1, Ordering::SeqCst) + 1 == INTERRUPT_FRAME {
                        t.request.lock().unwrap().send(()).unwrap();
                        t.done.lock().unwrap().recv().unwrap();
                    }
                }
                BpskAwgnChannel.transmit_and_demodulate(bits, eb_n0_db, rate, rng)
            }
        }

        const USAGE: &str = "Usage: sim_checkpoint_helper <checkpoint_dir> \
                             [--no-heartbeat] [--interrupt-in-point <index>]";
        let mut args = std::env::args().skip(1);
        let Some(dir) = args.next() else {
            eprintln!("{USAGE}");
            std::process::exit(2);
        };
        let ckpt_dir = PathBuf::from(dir);
        let (mut heartbeat, mut interrupt_point) = (Some(5), None);
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--no-heartbeat" => heartbeat = None,
                "--interrupt-in-point" => {
                    interrupt_point = args.next().and_then(|i| i.parse::<u32>().ok());
                    if interrupt_point.is_none() {
                        eprintln!("{USAGE}");
                        std::process::exit(2);
                    }
                }
                _ => {
                    eprintln!("{USAGE}");
                    std::process::exit(2);
                }
            }
        }

        std::fs::create_dir_all(&ckpt_dir).unwrap_or_else(|e| {
            eprintln!("Cannot create checkpoint dir: {e}");
            std::process::exit(2);
        });

        let code = LinearBlockCode::hamming(3);
        let h = gf2_coding::traits::block::ParityCheckMatrixAccess::parity_check_matrix(&code)
            .expect("Hamming code must have H");
        let decoder = OrbGrand::new(&h);
        let interrupt = Arc::new(AtomicBool::new(false));
        let trigger = interrupt_point.map(|point| {
            let (request, requested) = std::sync::mpsc::channel();
            let (set, done) = std::sync::mpsc::channel();
            let token = Arc::clone(&interrupt);
            std::thread::spawn(move || {
                requested.recv().unwrap();
                token.store(true, Ordering::SeqCst);
                set.send(()).unwrap();
            });
            InterruptTrigger {
                eb_n0_db: EbN0Db(f64::from(point)),
                frames: AtomicUsize::new(0),
                request: Mutex::new(request),
                done: Mutex::new(done),
            }
        });
        let channel = InterruptingChannel { trigger };

        let config = SimulationConfig {
            // Low SNR gives fast frame errors; point `i` is at `i` dB.
            eb_n0_points_db: vec![EbN0Db(0.0), EbN0Db(1.0), EbN0Db(2.0)],
            min_errors: 10,
            max_frames: 1000,
            max_decoder_iterations: 50,
            link: Some(LinkIdentity::new(
                "hamming r=3".parse().expect("a valid identity part"),
                "bpsk awgn".parse().expect("a valid identity part"),
                "orbgrand".parse().expect("a valid identity part"),
            )),
            rng_seed: Some(12345),
            output_path: Some(ckpt_dir.join("results.csv")),
            checkpoint_dir: Some(ckpt_dir.clone()),
            tracing_log_path: None,
            heartbeat_every_frames: heartbeat,
            interrupt: Arc::clone(&interrupt),
        };
        ctrlc::set_handler(move || interrupt.store(true, Ordering::SeqCst))
            .expect("install the SIGINT handler");

        match SimulationRunner::run_coded(&code, &decoder, &channel, &config) {
            Ok(_) => {}
            Err(SimulationError::Interrupted) => std::process::exit(1),
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(2);
            }
        }
    }

    #[cfg(not(feature = "sim-observability"))]
    {
        eprintln!("sim_checkpoint_helper requires the sim-observability feature");
        std::process::exit(2);
    }
}
