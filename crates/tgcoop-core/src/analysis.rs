//! Static analysis of a game executable: symbols, call targets, hook resolution.
//!
//! Works on the file's bytes, so it runs on any host OS. ELF executables with a symbol
//! table are supported; PE (Windows) support comes with the Windows port.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::path::Path;

use iced_x86::{Decoder, DecoderOptions, FlowControl, Instruction};
use object::{Object, ObjectSection, ObjectSymbol, ObjectSymbolTable, RelocationFlags, RelocationTarget};
use serde::Serialize;

use crate::catalog::HookSpec;

/// The read-only file map [`map_file`] returns.
pub use memmap2::Mmap;

// x86-64 ELF dynamic relocation types (System V ABI, AMD64 supplement).
const R_X86_64_64: u32 = 1;
const R_X86_64_GLOB_DAT: u32 = 6;
const R_X86_64_JUMP_SLOT: u32 = 7;
const R_X86_64_RELATIVE: u32 = 8;

#[derive(Debug, thiserror::Error)]
pub enum AnalysisError {
    #[error("cannot open {path}: {source}")]
    Open { path: String, source: std::io::Error },
    #[error("not an object file: {0}")]
    Parse(#[from] object::Error),
    #[error("{0} executables are not supported by the analyzer yet")]
    UnsupportedFormat(String),
    #[error("the executable has no symbol table (stripped)")]
    NoSymbols,
}

/// Maps a file read-only. The map must outlive the [`Analysis`] built on it.
pub fn map_file(path: &Path) -> Result<memmap2::Mmap, AnalysisError> {
    let open_err = |source| AnalysisError::Open {
        path: path.display().to_string(),
        source,
    };
    let file = File::open(path).map_err(open_err)?;
    // SAFETY: the map is read-only; a game update rewriting the file while we read it
    // could change the bytes under us, which gives wrong answers, not memory unsafety
    // in the sense Rust cares about for a &[u8] we only read.
    unsafe { memmap2::Mmap::map(&file) }.map_err(open_err)
}

#[derive(Debug, Clone, Serialize)]
pub struct Sym {
    /// Demangled path without the legacy hash suffix.
    pub name: String,
    /// Address in the file's virtual address space (not relocated).
    pub addr: u64,
    pub size: u64,
}

/// Where a GOT slot points, according to the dynamic relocations.
#[derive(Debug, Clone, PartialEq, Eq)]
enum GotTarget {
    Internal(u64),
    External(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum CallKind {
    /// `call rel32`
    Direct,
    /// `call [rip+disp]` through a GOT slot
    ViaGot,
    /// `jmp` to another function (tail call)
    TailJump,
    /// `call reg` or another indirect form: target unknown statically
    Indirect,
}

#[derive(Debug, Clone, Serialize)]
pub struct Call {
    /// Address of the call instruction.
    pub at: u64,
    pub kind: CallKind,
    pub target: Option<u64>,
    /// Name of the target: a symbol for internal targets, the imported name otherwise.
    pub target_name: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "status", rename_all = "kebab-case")]
pub enum HookStatus {
    Resolved { addr: u64, size: u64 },
    Missing { reason: String },
    Ambiguous { candidates: Vec<u64>, reason: String },
}

#[derive(Debug, Clone, Serialize)]
pub struct HookResolution {
    pub id: String,
    pub symbol: String,
    pub required: bool,
    #[serde(flatten)]
    pub status: HookStatus,
}

impl HookResolution {
    pub fn is_resolved(&self) -> bool {
        matches!(self.status, HookStatus::Resolved { .. })
    }
}

/// A parsed executable with its symbol index.
pub struct Analysis<'data> {
    file: object::File<'data>,
    syms: Vec<Sym>,
    by_name: HashMap<String, Vec<usize>>,
    /// Indices into `syms`, sorted by address.
    by_addr: Vec<usize>,
    got: HashMap<u64, GotTarget>,
}

impl<'data> Analysis<'data> {
    pub fn new(data: &'data [u8]) -> Result<Self, AnalysisError> {
        let file = object::File::parse(data)?;
        if file.format() != object::BinaryFormat::Elf {
            return Err(AnalysisError::UnsupportedFormat(format!("{:?}", file.format())));
        }
        let mut syms = Vec::new();
        for sym in file.symbols() {
            let is_code_or_data =
                matches!(sym.kind(), object::SymbolKind::Text | object::SymbolKind::Data);
            if !is_code_or_data || sym.is_undefined() || sym.address() == 0 {
                continue;
            }
            let Ok(raw) = sym.name() else { continue };
            syms.push(Sym {
                name: demangle(raw),
                addr: sym.address(),
                size: sym.size(),
            });
        }
        if syms.is_empty() {
            return Err(AnalysisError::NoSymbols);
        }
        let mut by_name: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, s) in syms.iter().enumerate() {
            by_name.entry(s.name.clone()).or_default().push(i);
        }
        let mut by_addr: Vec<usize> = (0..syms.len()).collect();
        by_addr.sort_by_key(|&i| (syms[i].addr, std::cmp::Reverse(syms[i].size)));
        let got = read_got(&file);
        Ok(Self {
            file,
            syms,
            by_name,
            by_addr,
            got,
        })
    }

    pub fn symbol_count(&self) -> usize {
        self.syms.len()
    }

    /// Symbols with exactly this demangled name, one per distinct address.
    pub fn lookup(&self, name: &str) -> Vec<&Sym> {
        let mut seen = HashSet::new();
        self.by_name
            .get(name)
            .into_iter()
            .flatten()
            .map(|&i| &self.syms[i])
            .filter(|s| seen.insert(s.addr))
            .collect()
    }

    /// Symbols whose demangled name contains `needle`, one per (name, address).
    pub fn search(&self, needle: &str) -> Vec<&Sym> {
        let mut seen = HashSet::new();
        let mut hits: Vec<&Sym> = self
            .syms
            .iter()
            .filter(|s| s.name.contains(needle))
            .filter(|s| seen.insert((s.name.as_str(), s.addr)))
            .collect();
        hits.sort_by(|a, b| a.name.cmp(&b.name).then(a.addr.cmp(&b.addr)));
        hits
    }

    /// The function symbol whose range contains `addr`.
    pub fn symbol_at(&self, addr: u64) -> Option<&Sym> {
        let pos = self.by_addr.partition_point(|&i| self.syms[i].addr <= addr);
        self.by_addr[..pos]
            .iter()
            .rev()
            .map(|&i| &self.syms[i])
            .take(8) // aliases share an address; a containing symbol is among the last few
            .find(|s| addr < s.addr + s.size.max(1))
    }

    /// The bytes of a function, read from the section that holds it.
    pub fn bytes_of(&self, sym: &Sym) -> Option<&'data [u8]> {
        let section = self
            .file
            .sections()
            .find(|s| s.address() <= sym.addr && sym.addr < s.address() + s.size())?;
        let data = section.data().ok()?;
        let start = (sym.addr - section.address()) as usize;
        data.get(start..start + sym.size as usize)
    }

    /// Every call and tail jump in a function, with targets named where possible.
    pub fn calls(&self, sym: &Sym) -> Vec<Call> {
        let Some(code) = self.bytes_of(sym) else {
            return Vec::new();
        };
        let mut decoder = Decoder::with_ip(64, code, sym.addr, DecoderOptions::NONE);
        let mut instr = Instruction::default();
        let mut calls = Vec::new();
        let end = sym.addr + sym.size;
        while decoder.can_decode() {
            decoder.decode_out(&mut instr);
            let (kind, target) = match instr.flow_control() {
                FlowControl::Call => (CallKind::Direct, Some(instr.near_branch_target())),
                FlowControl::IndirectCall if instr.is_ip_rel_memory_operand() => {
                    let slot = instr.ip_rel_memory_address();
                    match self.got.get(&slot) {
                        Some(GotTarget::Internal(addr)) => (CallKind::ViaGot, Some(*addr)),
                        Some(GotTarget::External(name)) => {
                            calls.push(Call {
                                at: instr.ip(),
                                kind: CallKind::ViaGot,
                                target: None,
                                target_name: Some(name.clone()),
                            });
                            continue;
                        }
                        None => (CallKind::Indirect, None),
                    }
                }
                FlowControl::IndirectCall => (CallKind::Indirect, None),
                FlowControl::UnconditionalBranch => {
                    let t = instr.near_branch_target();
                    if t >= sym.addr && t < end {
                        continue; // a jump inside the function
                    }
                    (CallKind::TailJump, Some(t))
                }
                _ => continue,
            };
            let target_name = target.and_then(|t| self.symbol_at(t)).map(|s| s.name.clone());
            calls.push(Call {
                at: instr.ip(),
                kind,
                target,
                target_name,
            });
        }
        calls
    }

    /// Resolves every hook point of the catalog.
    pub fn resolve_hooks(&self, specs: &[HookSpec]) -> Vec<HookResolution> {
        specs.iter().map(|spec| self.resolve_hook(spec)).collect()
    }

    pub fn resolve_hook(&self, spec: &HookSpec) -> HookResolution {
        let status = self.resolve_status(spec);
        HookResolution {
            id: spec.id.clone(),
            symbol: spec.symbol.clone(),
            required: spec.required,
            status,
        }
    }

    fn resolve_status(&self, spec: &HookSpec) -> HookStatus {
        let mut candidates = self.lookup(&spec.symbol);
        if candidates.is_empty() {
            return HookStatus::Missing {
                reason: "no symbol with this name".into(),
            };
        }
        if let Some(caller_name) = &spec.called_from {
            let callers = self.lookup(caller_name);
            let [caller] = callers.as_slice() else {
                return HookStatus::Missing {
                    reason: format!("caller `{caller_name}` has {} symbols, not exactly one", callers.len()),
                };
            };
            let targets: HashSet<u64> = self.calls(caller).iter().filter_map(|c| c.target).collect();
            candidates.retain(|s| targets.contains(&s.addr));
            if candidates.is_empty() {
                return HookStatus::Missing {
                    reason: format!("no candidate is called by `{caller_name}`"),
                };
            }
        }
        match candidates.as_slice() {
            [one] => HookStatus::Resolved {
                addr: one.addr,
                size: one.size,
            },
            many => HookStatus::Ambiguous {
                candidates: many.iter().map(|s| s.addr).collect(),
                reason: "several functions share this name; add `called_from` to the hook".into(),
            },
        }
    }
}

/// Demangles a Rust symbol without its hash; other names are returned as they are.
pub fn demangle(raw: &str) -> String {
    match rustc_demangle::try_demangle(raw) {
        Ok(d) => format!("{d:#}"),
        Err(_) => raw.to_owned(),
    }
}

fn read_got(file: &object::File<'_>) -> HashMap<u64, GotTarget> {
    let mut got = HashMap::new();
    let Some(relocs) = file.dynamic_relocations() else {
        return got;
    };
    let dynsym = file.dynamic_symbol_table();
    for (offset, reloc) in relocs {
        let RelocationFlags::Elf { r_type } = reloc.flags() else {
            continue;
        };
        let target = match r_type {
            R_X86_64_RELATIVE => GotTarget::Internal(reloc.addend() as u64),
            R_X86_64_GLOB_DAT | R_X86_64_JUMP_SLOT | R_X86_64_64 => {
                let RelocationTarget::Symbol(index) = reloc.target() else {
                    continue;
                };
                let Some(sym) = dynsym.as_ref().and_then(|t| t.symbol_by_index(index).ok()) else {
                    continue;
                };
                if sym.is_definition() && sym.address() != 0 {
                    GotTarget::Internal(sym.address().wrapping_add(reloc.addend() as u64))
                } else {
                    GotTarget::External(sym.name().map(demangle).unwrap_or_default())
                }
            }
            _ => continue,
        };
        got.insert(offset, target);
    }
    got
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::HookRole;

    // Planted on purpose: the test binary's own symbols are the known answer.
    #[inline(never)]
    pub fn planted_callee(x: u64) -> u64 {
        std::hint::black_box(x.wrapping_mul(31).rotate_left(7))
    }

    #[inline(never)]
    pub fn planted_caller(x: u64) -> u64 {
        planted_callee(std::hint::black_box(x)) + 1
    }

    fn spec(symbol: &str, called_from: Option<&str>) -> HookSpec {
        HookSpec {
            id: "t".into(),
            symbol: symbol.into(),
            called_from: called_from.map(str::to_owned),
            role: HookRole::Capture,
            required: true,
            note: String::new(),
        }
    }

    #[test]
    fn finds_planted_functions_and_the_call_between_them() {
        assert_eq!(planted_caller(1), planted_callee(1) + 1);
        let exe = std::env::current_exe().unwrap();
        let map = map_file(&exe).unwrap();
        let a = Analysis::new(&map).unwrap();

        let callee_name = "tgcoop_core::analysis::tests::planted_callee";
        let caller_name = "tgcoop_core::analysis::tests::planted_caller";
        let callee = a.lookup(callee_name);
        let caller = a.lookup(caller_name);
        assert_eq!(callee.len(), 1, "callee symbol");
        assert_eq!(caller.len(), 1, "caller symbol");

        let calls = a.calls(caller[0]);
        assert!(
            calls.iter().any(|c| c.target == Some(callee[0].addr)),
            "the caller's calls must include the callee: {calls:?}"
        );
        assert_eq!(a.symbol_at(callee[0].addr + 1).map(|s| s.name.as_str()), Some(callee_name));

        // Resolution with and without the caller filter.
        assert!(a.resolve_hook(&spec(callee_name, None)).is_resolved());
        assert!(a.resolve_hook(&spec(callee_name, Some(caller_name))).is_resolved());
        // The callee does not call the caller: the filter must reject it.
        let wrong = a.resolve_hook(&spec(caller_name, Some(callee_name)));
        assert!(matches!(wrong.status, HookStatus::Missing { .. }), "{wrong:?}");
        let missing = a.resolve_hook(&spec("no::such::function", None));
        assert!(matches!(missing.status, HookStatus::Missing { .. }));
    }

    #[test]
    fn demangles_legacy_symbols_without_hash() {
        assert_eq!(
            demangle("_ZN11tgcoop_core8analysis4test17h0123456789abcdefE"),
            "tgcoop_core::analysis::test"
        );
        assert_eq!(demangle("memcpy"), "memcpy");
    }
}
