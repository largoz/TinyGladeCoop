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
    #[error("PDB: {0}")]
    Pdb(String),
}

/// The field a function increments in place, as a counter: `mov r, qword [b + d]`, then
/// `inc r` (or `add r, 1`), then `mov qword [b + d], r`. Returns `d`, when the function
/// increments exactly one such field (none, or two different ones, is an error).
///
/// Used for the game's wall id counter: `InnerWalls::new_wall` takes the next id this way.
pub fn incremented_field(code: &[u8], ip: u64) -> Result<i64, String> {
    use iced_x86::{Code, OpKind, Register};
    let mut decoder = Decoder::with_ip(64, code, ip, DecoderOptions::NONE);
    let instrs: Vec<Instruction> = decoder.iter().collect();
    let load = |i: &Instruction| -> Option<(Register, Register, u64)> {
        (i.code() == Code::Mov_r64_rm64
            && i.op1_kind() == OpKind::Memory
            && i.memory_index() == Register::None
            && i.memory_base() != Register::RIP)
            .then(|| (i.op0_register(), i.memory_base(), i.memory_displacement64()))
    };
    let increments = |i: &Instruction, r: Register| -> bool {
        (i.code() == Code::Inc_rm64 && i.op0_kind() == OpKind::Register && i.op0_register() == r)
            || (matches!(i.code(), Code::Add_rm64_imm8 | Code::Add_rm64_imm32)
                && i.op0_kind() == OpKind::Register
                && i.op0_register() == r
                && i.immediate64() == 1)
    };
    let stores = |i: &Instruction, r: Register, base: Register, disp: u64| -> bool {
        i.code() == Code::Mov_rm64_r64
            && i.op0_kind() == OpKind::Memory
            && i.memory_base() == base
            && i.memory_index() == Register::None
            && i.memory_displacement64() == disp
            && i.op1_register() == r
    };
    let mut found: Vec<i64> = Vec::new();
    for w in instrs.windows(3) {
        if let Some((r, base, disp)) = load(&w[0])
            && increments(&w[1], r)
            && stores(&w[2], r, base, disp)
        {
            let d = disp as i64;
            if !found.contains(&d) {
                found.push(d);
            }
        }
    }
    match found.as_slice() {
        [d] => Ok(*d),
        [] => Err("no field is incremented in place".into()),
        many => Err(format!("several fields are incremented in place: {many:x?}")),
    }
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

/// A constant an argument register holds at a call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ArgValue {
    /// Address loaded with `lea reg, [rip+X]`.
    Addr(u64),
    /// Immediate loaded with `mov reg, imm`.
    Imm(u64),
}

/// Calling convention of the analyzed executable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Abi {
    /// System V x86-64 (Linux): integer arguments in rdi, rsi, rdx, rcx, r8, r9.
    SysV,
    /// Windows x64: rcx, rdx, r8, r9, then the stack at [rsp+0x20], [rsp+0x28], ...
    Win64,
}

impl Abi {
    /// Where the first six integer arguments live, by position (a hidden return pointer
    /// counts as argument 0 in both conventions).
    pub fn arg_names(self) -> [&'static str; 6] {
        match self {
            Abi::SysV => ["rdi", "rsi", "rdx", "rcx", "r8", "r9"],
            Abi::Win64 => ["rcx", "rdx", "r8", "r9", "[rsp+0x20]", "[rsp+0x28]"],
        }
    }
}

/// One call with the constants of its first six integer arguments, by ABI position.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct CallSite {
    pub at: u64,
    pub target: u64,
    pub args: [Option<ArgValue>; 6],
}

#[derive(Debug, Clone, Serialize)]
pub struct CallSiteResolution {
    pub id: String,
    pub required: bool,
    pub site: Option<CallSite>,
    pub error: Option<String>,
}

pub use crate::catalog::CallSiteSpec;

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
    abi: Abi,
    syms: Vec<Sym>,
    by_name: HashMap<String, Vec<usize>>,
    /// Indices into `syms`, sorted by address.
    by_addr: Vec<usize>,
    got: HashMap<u64, GotTarget>,
    /// PE only: the PDB's identity, checked against the executable's CodeView record.
    pdb_identity: Option<String>,
}

impl<'data> Analysis<'data> {
    /// An ELF executable with its own symbol table. A PE executable needs its PDB:
    /// see [`Analysis::with_pdb`].
    pub fn new(data: &'data [u8]) -> Result<Self, AnalysisError> {
        let file = object::File::parse(data)?;
        match file.format() {
            object::BinaryFormat::Elf => {}
            object::BinaryFormat::Pe => {
                return Err(AnalysisError::UnsupportedFormat("PE without its PDB (use with_pdb)".into()));
            }
            other => return Err(AnalysisError::UnsupportedFormat(format!("{other:?}"))),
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
        let got = read_got(&file);
        Self::assemble(file, Abi::SysV, syms, got, None)
    }

    /// A PE executable with the PDB built with it. Names come from the PDB's public
    /// symbols, function extents from the executable's `.pdata` unwind table. Refuses a
    /// PDB whose GUID and age differ from the executable's CodeView record: a PDB of
    /// another build would give confident wrong addresses.
    pub fn with_pdb(data: &'data [u8], pdb_data: &[u8]) -> Result<Self, AnalysisError> {
        use pdb::FallibleIterator;
        let file = object::File::parse(data)?;
        if file.format() != object::BinaryFormat::Pe {
            return Err(AnalysisError::UnsupportedFormat(format!("{:?} with a PDB", file.format())));
        }
        let pdb_err = |e: pdb::Error| AnalysisError::Pdb(e.to_string());
        let mut pdb = pdb::PDB::open(std::io::Cursor::new(pdb_data)).map_err(pdb_err)?;
        let info = pdb.pdb_information().map_err(pdb_err)?;
        let dbi_age = pdb.debug_information().map_err(pdb_err)?.age();
        let pdb_guid = info.guid.to_bytes_le();
        let cv = file.pdb_info().ok().flatten().ok_or(AnalysisError::Pdb("the executable names no PDB".into()))?;
        let age = dbi_age.unwrap_or(info.age);
        if !pdb_matches(cv.guid(), cv.age(), pdb_guid, age) {
            return Err(AnalysisError::Pdb(format!(
                "PDB does not belong to this executable (exe GUID {} age {}, PDB GUID {} age {age})",
                hex_bytes(&cv.guid()),
                cv.age(),
                hex_bytes(&pdb_guid)
            )));
        }
        let identity = format!("{}{:x}", hex_bytes(&cv.guid()), cv.age());

        let base = file.relative_address_base();
        let extents = pdata_extents(data);
        let address_map = pdb.address_map().map_err(pdb_err)?;
        let globals = pdb.global_symbols().map_err(pdb_err)?;
        let mut raw: Vec<(u64, String)> = Vec::new();
        let mut iter = globals.iter();
        while let Some(symbol) = iter.next().map_err(pdb_err)? {
            if let Ok(pdb::SymbolData::Public(p)) = symbol.parse()
                && let Some(rva) = p.offset.to_rva(&address_map)
            {
                raw.push((u64::from(rva.0), p.name.to_string().into_owned()));
            }
        }
        // Procedure records of every module: local (internal) functions are not public,
        // and these carry exact lengths.
        let mut proc_len: HashMap<u64, u64> = HashMap::new();
        let dbi = pdb.debug_information().map_err(pdb_err)?;
        let mut modules = dbi.modules().map_err(pdb_err)?;
        while let Some(module) = modules.next().map_err(pdb_err)? {
            let Ok(Some(info)) = pdb.module_info(&module) else { continue };
            let Ok(mut symbols) = info.symbols() else { continue };
            while let Ok(Some(symbol)) = symbols.next() {
                if let Ok(pdb::SymbolData::Procedure(p)) = symbol.parse()
                    && let Some(rva) = p.offset.to_rva(&address_map)
                {
                    let rva = u64::from(rva.0);
                    proc_len.insert(rva, u64::from(p.len));
                    raw.push((rva, p.name.to_string().into_owned()));
                }
            }
        }
        // Sizes: the procedure length; else the .pdata extent when one starts at the
        // symbol; else up to the next symbol (leaf functions have no unwind entry).
        let mut starts: Vec<u64> = raw.iter().map(|(rva, _)| *rva).collect();
        starts.sort_unstable();
        starts.dedup();
        let syms = raw
            .into_iter()
            .map(|(rva, name)| {
                let next = starts.partition_point(|&s| s <= rva);
                let gap = starts.get(next).map_or(0, |&n| n - rva);
                let size = proc_len
                    .get(&rva)
                    .copied()
                    .or_else(|| extents.get(&rva).map(|&end| end - rva))
                    .unwrap_or(gap);
                Sym { name: demangle(&name), addr: base + rva, size }
            })
            .collect();
        Self::assemble(file, Abi::Win64, syms, HashMap::new(), Some(identity))
    }

    fn assemble(
        file: object::File<'data>,
        abi: Abi,
        syms: Vec<Sym>,
        got: HashMap<u64, GotTarget>,
        pdb_identity: Option<String>,
    ) -> Result<Self, AnalysisError> {
        if syms.is_empty() {
            return Err(AnalysisError::NoSymbols);
        }
        let mut by_name: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, s) in syms.iter().enumerate() {
            by_name.entry(s.name.clone()).or_default().push(i);
        }
        let mut by_addr: Vec<usize> = (0..syms.len()).collect();
        by_addr.sort_by_key(|&i| (syms[i].addr, std::cmp::Reverse(syms[i].size)));
        Ok(Self {
            file,
            abi,
            syms,
            by_name,
            by_addr,
            got,
            pdb_identity,
        })
    }

    pub fn abi(&self) -> Abi {
        self.abi
    }

    pub fn symbol_count(&self) -> usize {
        self.syms.len()
    }

    /// The executable's build identity: the ELF build id, or for PE the GUID and age the
    /// executable and its PDB share. Lowercase hex.
    pub fn build_id(&self) -> Option<String> {
        if let Some(id) = &self.pdb_identity {
            return Some(id.clone());
        }
        let id = self.file.build_id().ok().flatten()?;
        Some(id.iter().map(|b| format!("{b:02x}")).collect())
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

    /// Every call site in the executable whose target is `target` (direct calls, calls
    /// through the GOT and tail jumps), as (calling function, call). Decodes every
    /// function once: seconds on a large binary.
    pub fn callers_of(&self, target: u64) -> Vec<(&Sym, Call)> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for &i in &self.by_addr {
            let f = &self.syms[i];
            if f.size == 0 || !seen.insert(f.addr) {
                continue; // aliases share code: decode each address once
            }
            for call in self.calls(f) {
                if call.target == Some(target) {
                    out.push((f, call));
                }
            }
        }
        out
    }

    /// Calls from `caller` to functions named `callee`, with the constants their first six
    /// integer arguments hold (by ABI position, see [`Abi`]). Tracked since the previous
    /// call: `lea reg, [rip+X]`, `mov reg, imm`, register copies, and on Windows constant
    /// stores to the stack argument slots; anything else writing a register makes it
    /// unknown.
    pub fn call_sites(&self, caller: &Sym, callee: &str) -> Vec<CallSite> {
        use iced_x86::{InstructionInfoFactory, Mnemonic, OpAccess, OpKind, Register};
        let Some(code) = self.bytes_of(caller) else {
            return Vec::new();
        };
        let wanted: HashSet<u64> = self.lookup(callee).iter().map(|s| s.addr).collect();
        let mut decoder = Decoder::with_ip(64, code, caller.addr, DecoderOptions::NONE);
        let mut info = InstructionInfoFactory::new();
        let mut instr = Instruction::default();
        let mut regs: HashMap<Register, ArgValue> = HashMap::new();
        let mut stack: HashMap<i64, ArgValue> = HashMap::new();
        let mut out = Vec::new();
        while decoder.can_decode() {
            decoder.decode_out(&mut instr);
            if instr.flow_control() == FlowControl::Call {
                let target = instr.near_branch_target();
                if wanted.contains(&target) {
                    let r = |reg: Register| regs.get(&reg).copied();
                    let args = match self.abi {
                        Abi::SysV => [r(Register::RDI), r(Register::RSI), r(Register::RDX), r(Register::RCX), r(Register::R8), r(Register::R9)],
                        Abi::Win64 => [
                            r(Register::RCX),
                            r(Register::RDX),
                            r(Register::R8),
                            r(Register::R9),
                            stack.get(&0x20).copied(),
                            stack.get(&0x28).copied(),
                        ],
                    };
                    out.push(CallSite { at: instr.ip(), target, args });
                }
                regs.clear();
                stack.clear();
                continue;
            }
            // Constant stores to [rsp+disp] (Windows passes arguments 5+ there).
            if instr.mnemonic() == Mnemonic::Mov
                && instr.op0_kind() == OpKind::Memory
                && instr.memory_base() == Register::RSP
                && instr.memory_index() == Register::None
            {
                let disp = instr.memory_displacement64() as i64;
                let value = match instr.op1_kind() {
                    OpKind::Register => regs.get(&instr.op1_register().full_register()).copied(),
                    OpKind::Immediate32 | OpKind::Immediate32to64 | OpKind::Immediate64 => Some(ArgValue::Imm(instr.immediate(1))),
                    _ => None,
                };
                match value {
                    Some(v) => stack.insert(disp, v),
                    None => stack.remove(&disp),
                };
                continue;
            }
            // Constant loads into registers.
            if instr.op_count() == 2 && instr.op0_kind() == OpKind::Register {
                let dst = instr.op0_register().full_register();
                let value = match (instr.mnemonic(), instr.op1_kind()) {
                    (Mnemonic::Lea, OpKind::Memory) if instr.is_ip_rel_memory_operand() => {
                        Some(ArgValue::Addr(instr.ip_rel_memory_address()))
                    }
                    (Mnemonic::Mov, OpKind::Immediate32 | OpKind::Immediate64 | OpKind::Immediate32to64) => {
                        Some(ArgValue::Imm(instr.immediate(1)))
                    }
                    (Mnemonic::Mov, OpKind::Register) => regs.get(&instr.op1_register().full_register()).copied(),
                    _ => None,
                };
                if let Some(v) = value {
                    regs.insert(dst, v);
                    continue;
                }
            }
            // Anything else that writes a register makes it unknown.
            for used in info.info(&instr).used_registers() {
                if matches!(used.access(), OpAccess::Write | OpAccess::ReadWrite | OpAccess::CondWrite | OpAccess::ReadCondWrite) {
                    regs.remove(&used.register().full_register());
                }
            }
        }
        out
    }

    /// Bytes at a virtual address, up to `len`, from the section holding it.
    /// The address the executable's symbols assume it is loaded at: the ELF's zero, the
    /// PE's `ImageBase` from the file. (A running Windows module's own header is no
    /// source for this: the loader rewrites `ImageBase` there to the actual base.)
    pub fn image_base(&self) -> u64 {
        self.file.relative_address_base()
    }

    /// The import slot of a Steam API function: the GOT slot (ELF) or the IAT entry in
    /// `steam_api64.dll`'s imports (PE). `data` is the executable's bytes.
    pub fn steam_import_slot(&self, data: &[u8], name: &str) -> Option<u64> {
        match self.abi {
            Abi::SysV => self.elf_import_slot(name),
            Abi::Win64 => pe_import_slot(data, STEAM_API_DLL, name),
        }
    }

    /// The GOT slot through which an ELF executable reaches the external function `name`
    /// (the dynamic linker writes its address there). PE: see [`pe_import_slot`].
    pub fn elf_import_slot(&self, name: &str) -> Option<u64> {
        self.got
            .iter()
            .find(|(_, t)| matches!(t, GotTarget::External(n) if n == name))
            .map(|(slot, _)| *slot)
    }

    pub fn bytes_at(&self, addr: u64, len: usize) -> Option<&'data [u8]> {
        let section = self
            .file
            .sections()
            .find(|s| s.address() <= addr && addr < s.address() + s.size())?;
        let data = section.data().ok()?;
        let start = (addr - section.address()) as usize;
        data.get(start..(start + len).min(data.len()))
    }

    /// Resolves a call-site rule of the catalog.
    pub fn resolve_call_site(&self, spec: &CallSiteSpec) -> CallSiteResolution {
        let status = (|| {
            let callers = self.lookup(&spec.caller);
            let [caller] = callers.as_slice() else {
                return Err(format!("caller `{}` has {} symbols, not exactly one", spec.caller, callers.len()));
            };
            let mut sites = self.call_sites(caller, &spec.callee);
            if let Some(rule) = &spec.arg_str {
                let i = rule.arg;
                if i >= 6 {
                    return Err(format!("argument position {i} is past the six tracked"));
                }
                sites.retain(|s| match s.args[i] {
                    Some(ArgValue::Addr(a)) => self.bytes_at(a, rule.prefix.len()) == Some(rule.prefix.as_bytes()),
                    _ => false,
                });
            }
            match sites.as_slice() {
                [one] => Ok(*one),
                [] => Err("no call site matches".into()),
                many => Err(format!("{} call sites match; tighten the rule", many.len())),
            }
        })();
        CallSiteResolution {
            id: spec.id.clone(),
            required: spec.required,
            site: status.as_ref().ok().copied(),
            error: status.err(),
        }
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
        for callee_name in &spec.calls {
            let callees: HashSet<u64> = self.lookup(callee_name).iter().map(|s| s.addr).collect();
            if callees.is_empty() {
                return HookStatus::Missing {
                    reason: format!("`{callee_name}` (which the hook must call) is not in this build"),
                };
            }
            candidates.retain(|s| self.calls(s).iter().any(|c| c.target.is_some_and(|t| callees.contains(&t))));
            if candidates.is_empty() {
                return HookStatus::Missing {
                    reason: format!("no candidate calls `{callee_name}`"),
                };
            }
        }
        if spec.any_identical && candidates.len() > 1 && candidates.iter().all(|s| s.size == candidates[0].size) {
            candidates.sort_by_key(|s| s.addr);
            candidates.truncate(1);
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

/// RVA of an exported function of a PE DLL (read from the file, nothing is loaded).
pub fn export_rva(dll: &[u8], name: &str) -> Option<u64> {
    let file = object::File::parse(dll).ok()?;
    let base = file.relative_address_base();
    file.exports()
        .ok()?
        .into_iter()
        .find(|e| e.name() == name.as_bytes())
        .map(|e| e.address() - base)
}

/// The Steam API function through which the game fetches its Steam callbacks (manual
/// dispatch): the agent watches them by swapping the game's import slot for it.
pub const STEAM_CALLBACK_IMPORT: &str = "SteamAPI_ManualDispatch_GetNextCallback";
/// The Steam API library of the Windows build.
pub const STEAM_API_DLL: &str = "steam_api64.dll";

/// Address (image base + RVA) of the import slot through which a PE executable calls
/// `dll!name`: the loader writes the function's address there. Read from the file.
pub fn pe_import_slot(data: &[u8], dll: &str, name: &str) -> Option<u64> {
    use object::LittleEndian as LE;
    use object::read::pe::{ImageNtHeaders, ImageOptionalHeader, ImageThunkData, PeFile64};
    let pe = PeFile64::parse(data).ok()?;
    let base = pe.nt_headers().optional_header().image_base();
    let table = pe.import_table().ok()??;
    let mut descriptors = table.descriptors().ok()?;
    while let Some(d) = descriptors.next().ok()? {
        let lib = table.name(d.name.get(LE)).ok()?;
        if !lib.eq_ignore_ascii_case(dll.as_bytes()) {
            continue;
        }
        let iat = d.first_thunk.get(LE);
        let lookup = match d.original_first_thunk.get(LE) {
            0 => iat,
            rva => rva,
        };
        let mut thunks = table.thunks(lookup).ok()?;
        let mut i = 0u32;
        while let Some(thunk) = thunks.next::<object::pe::ImageNtHeaders64>().ok()? {
            if !thunk.is_ordinal()
                && let Ok((_hint, n)) = table.hint_name(thunk.address())
                && n == name.as_bytes()
            {
                return Some(base + u64::from(iat) + u64::from(i) * 8);
            }
            i += 1;
        }
    }
    None
}

/// File name of the PDB a PE executable names in its CodeView record.
pub fn pdb_file_name(data: &[u8]) -> Option<String> {
    let file = object::File::parse(data).ok()?;
    let cv = file.pdb_info().ok().flatten()?;
    let path = String::from_utf8_lossy(cv.path()).into_owned();
    path.rsplit(['\\', '/']).next().map(str::to_owned)
}

/// The executable's CodeView record and the PDB agree on GUID and age.
fn pdb_matches(exe_guid: [u8; 16], exe_age: u32, pdb_guid: [u8; 16], pdb_age: u32) -> bool {
    exe_guid == pdb_guid && exe_age == pdb_age
}

fn hex_bytes(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Function extents from a PE's exception directory (`.pdata`): begin RVA -> end RVA.
fn pdata_extents(data: &[u8]) -> HashMap<u64, u64> {
    use object::read::pe::PeFile64;
    let mut out = HashMap::new();
    let Ok(pe) = PeFile64::parse(data) else { return out };
    let Some(dir) = pe.data_directory(object::pe::IMAGE_DIRECTORY_ENTRY_EXCEPTION) else {
        return out;
    };
    let sections = pe.section_table();
    let Ok(bytes) = dir.data(data, &sections) else { return out };
    for entry in bytes.chunks_exact(12) {
        let begin = u32::from_le_bytes([entry[0], entry[1], entry[2], entry[3]]);
        let end = u32::from_le_bytes([entry[4], entry[5], entry[6], entry[7]]);
        if end > begin {
            out.insert(u64::from(begin), u64::from(end));
        }
    }
    out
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
            calls: Vec::new(),
            any_identical: false,
            role: HookRole::Capture,
            required: true,
            note: String::new(),
        }
    }

    // `InnerWalls::new_wall`'s counter increment, as the two builds of 25804425 hold it
    // (objdump of the Linux executable at 0x20527bb and the Windows one at 0x140b0ec95).
    const LINUX_INC: [u8; 17] = [
        0x4c, 0x8b, 0xb7, 0xc0, 0, 0, 0, // mov r14, [rdi+0xc0]
        0x49, 0xff, 0xc6, // inc r14
        0x4c, 0x89, 0xb7, 0xc0, 0, 0, 0, // mov [rdi+0xc0], r14
    ];
    const WINDOWS_INC: [u8; 17] = [
        0x48, 0x8b, 0xb7, 0xc0, 0, 0, 0, // mov rsi, [rdi+0xc0]
        0x48, 0xff, 0xc6, // inc rsi
        0x48, 0x89, 0xb7, 0xc0, 0, 0, 0, // mov [rdi+0xc0], rsi
    ];
    const NOP: u8 = 0x90;

    #[test]
    fn the_wall_counter_is_found_in_both_builds() {
        for bytes in [&LINUX_INC[..], &WINDOWS_INC[..]] {
            let mut code = vec![NOP, NOP];
            code.extend_from_slice(bytes);
            code.push(0xc3);
            assert_eq!(incremented_field(&code, 0x1000), Ok(0xc0));
        }
    }

    #[test]
    fn a_counter_needs_load_increment_and_store_of_one_field() {
        // Stored to another field: not a counter.
        let mut other = LINUX_INC;
        other[13] = 0xc8;
        assert!(incremented_field(&other, 0).is_err());
        // Something between the increment and the store: not the pattern.
        let mut gap = LINUX_INC[..10].to_vec();
        gap.push(NOP);
        gap.extend_from_slice(&LINUX_INC[10..]);
        assert!(incremented_field(&gap, 0).is_err());
        // Two different counters: ambiguous.
        let mut two = LINUX_INC.to_vec();
        let mut second = LINUX_INC;
        second[3] = 0xc8;
        second[13] = 0xc8;
        two.extend_from_slice(&second);
        let e = incremented_field(&two, 0).unwrap_err();
        assert!(e.contains("several"), "{e}");
        // The same counter twice is still one field.
        let twice = [LINUX_INC, LINUX_INC].concat();
        assert_eq!(incremented_field(&twice, 0), Ok(0xc0));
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
        let callers = a.callers_of(callee[0].addr);
        assert!(
            callers.iter().any(|(f, _)| f.name == caller_name),
            "the reverse search finds the planted caller: {:?}",
            callers.iter().map(|(f, _)| &f.name).collect::<Vec<_>>()
        );
        assert!(
            a.callers_of(caller[0].addr).iter().all(|(f, _)| f.name != callee_name),
            "and not the other way round"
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
    fn a_pdb_of_another_build_is_refused() {
        let guid = [7u8; 16];
        assert!(pdb_matches(guid, 3, guid, 3), "control: the same GUID and age match");
        let mut other = guid;
        other[15] ^= 1;
        assert!(!pdb_matches(guid, 3, other, 3), "one GUID byte differs");
        assert!(!pdb_matches(guid, 3, guid, 4), "the age differs");
    }

    #[test]
    fn abi_argument_positions() {
        assert_eq!(Abi::SysV.arg_names()[2], "rdx");
        assert_eq!(Abi::Win64.arg_names()[2], "r8");
        assert_eq!(Abi::Win64.arg_names()[4], "[rsp+0x20]");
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
