use crate::gpu::CHASE_GROUP;

#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Strat {
    FullCopy,
    MirrorRam,
    VramCopy,
    Rebar,
    InPlace,
}

impl Strat {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Strat::FullCopy => "full_copy",
            Strat::MirrorRam => "mirror_ram",
            Strat::VramCopy => "vram_copy",
            Strat::Rebar => "rebar",
            Strat::InPlace => "inplace",
        }
    }
    pub(crate) fn parse(s: &str) -> Option<Strat> {
        [
            Strat::FullCopy,
            Strat::MirrorRam,
            Strat::VramCopy,
            Strat::Rebar,
            Strat::InPlace,
        ]
        .into_iter()
        .find(|x| x.name() == s)
    }
    pub(crate) fn write_watched(self) -> bool {
        matches!(self, Strat::MirrorRam | Strat::VramCopy | Strat::Rebar)
    }
}

#[derive(Clone)]
pub(crate) struct Cfg {
    pub(crate) size_mib: usize,
    pub(crate) frames: usize,
    pub(crate) warmup: usize,
    pub(crate) dirty: Vec<f64>,
    pub(crate) strats: Vec<Strat>,
    pub(crate) adapter: Option<u32>,
    pub(crate) warp: bool,
    pub(crate) chase_threads: u32,
    pub(crate) chase_steps: u32,
    pub(crate) lat_steps: u32,
    /// What the current pass reads; `read_fractions` is the list the whole run goes through.
    pub(crate) read_fraction: f64,
    pub(crate) read_fractions: Vec<f64>,
    pub(crate) out_dir: String,
}

pub(crate) fn usage() -> ! {
    eprintln!(
        "usage: d3d12-hostmem-bench [options]\n\
         --size-mib N        size of the CPU block (default 256, max 2048)\n\
         --frames N          measured frames per case (default 20)\n\
         --warmup N          unmeasured frames per case (default 3)\n\
         --dirty a,b,..      fractions of 64 KiB blocks the CPU writes per frame (default 0,0.01,0.1,0.5,1)\n\
         --strategies a,b,.. full_copy,mirror_ram,vram_copy,rebar,inplace (default all)\n\
         --adapter N         DXGI adapter index (default: first hardware adapter)\n\
         --warp              use the first software adapter (Microsoft Basic Render Driver)\n\
                             instead of the first hardware adapter\n\
         --chase-threads N   parallel pointer chains (default 4096)\n\
         --chase-steps N     dependent loads per chain (default 512)\n\
         --lat-steps N       dependent loads of the single-chain latency pass (default 256)\n\
         --read-fraction a,b fractions of the block the GPU touches per frame, 0.01..1: the seq pass\n\
                             reads that share, the chase pass does that share of its steps\n\
                             (default 1,0.1,0.01)\n\
         --out DIR           where results go (default results)\n\
         --list              list adapters and exit\n\
         --version           print the version and exit"
    );
    std::process::exit(2)
}

pub(crate) fn parse_args() -> (Cfg, bool) {
    let mut c = Cfg {
        size_mib: 256,
        frames: 20,
        warmup: 3,
        dirty: vec![0.0, 0.01, 0.1, 0.5, 1.0],
        strats: vec![
            Strat::FullCopy,
            Strat::MirrorRam,
            Strat::VramCopy,
            Strat::Rebar,
            Strat::InPlace,
        ],
        adapter: None,
        warp: false,
        chase_threads: 4096,
        chase_steps: 512,
        lat_steps: 256,
        read_fraction: 1.0,
        read_fractions: vec![1.0, 0.1, 0.01],
        out_dir: "results".into(),
    };
    let mut list = false;
    let a: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    let val = |i: &mut usize| -> String {
        *i += 1;
        a.get(*i).cloned().unwrap_or_else(|| usage())
    };
    while i < a.len() {
        match a[i].as_str() {
            "--size-mib" => c.size_mib = val(&mut i).parse().unwrap_or_else(|_| usage()),
            "--frames" => c.frames = val(&mut i).parse().unwrap_or_else(|_| usage()),
            "--warmup" => c.warmup = val(&mut i).parse().unwrap_or_else(|_| usage()),
            "--dirty" => {
                c.dirty = val(&mut i)
                    .split(',')
                    .map(|x| {
                        x.trim()
                            .parse::<f64>()
                            .unwrap_or_else(|_| usage())
                            .clamp(0.0, 1.0)
                    })
                    .collect()
            }
            "--strategies" => {
                c.strats = val(&mut i)
                    .split(',')
                    .map(|x| Strat::parse(x.trim()).unwrap_or_else(|| usage()))
                    .collect()
            }
            "--adapter" => c.adapter = Some(val(&mut i).parse().unwrap_or_else(|_| usage())),
            "--chase-threads" => c.chase_threads = val(&mut i).parse().unwrap_or_else(|_| usage()),
            "--chase-steps" => c.chase_steps = val(&mut i).parse().unwrap_or_else(|_| usage()),
            "--lat-steps" => c.lat_steps = val(&mut i).parse().unwrap_or_else(|_| usage()),
            "--read-fraction" | "--read-fractions" => {
                c.read_fractions = val(&mut i)
                    .split(',')
                    .map(|x| {
                        let f: f64 = x.trim().parse().unwrap_or_else(|_| usage());
                        if f.is_finite() {
                            f.clamp(0.01, 1.0)
                        } else {
                            1.0
                        }
                    })
                    .collect()
            }
            "--out" => c.out_dir = val(&mut i),
            "--warp" => c.warp = true,
            "--list" => list = true,
            "--version" => {
                println!("d3d12-hostmem-bench {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            _ => usage(),
        }
        i += 1;
    }
    c.size_mib = c.size_mib.clamp(16, 2048);
    c.frames = c.frames.max(1);
    c.lat_steps = c.lat_steps.max(1);
    c.read_fractions.dedup();
    if c.read_fractions.is_empty() {
        usage();
    }
    c.read_fraction = c.read_fractions[0];
    c.chase_threads = (c.chase_threads.max(CHASE_GROUP) / CHASE_GROUP) * CHASE_GROUP;
    (c, list)
}
