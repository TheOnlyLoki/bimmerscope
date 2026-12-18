//! Writer for SGBD files (`.prg` / `.grp`), the inverse of `sgbd::Sgbd::parse`.
//!
//! Layout (see `crates/sgbd/src/lib.rs`): magic, header words (kind at 0x10,
//! array size at 0x18, section pointers at 0x7C, 0x84, 0x88, 0x90, 0x94), then
//! the sections. Everything but the header words and the uses/job/description
//! counts is XOR 0xF7. Text is Windows-1252.
//!
//! Every file made here says it is synthetic (version block and description).

use std::path::{Path, PathBuf};

const MAGIC: &[u8] = b"@EDIABAS OBJECT";
const XOR_KEY: u8 = 0xF7;
const HEADER_LEN: usize = 0xA0;
const OFF_KIND: usize = 0x10;
const OFF_ARRAY_SIZE: usize = 0x18;
const OFF_USES: usize = 0x7C;
const OFF_TABLES: usize = 0x84;
const OFF_JOBS: usize = 0x88;
const OFF_DESC: usize = 0x90;
const OFF_VERSION: usize = 0x94;
const JOB_RECORD: usize = 0x44;
const TABLE_RECORD: usize = 0x50;
const USES_RECORD: usize = 0x100;
const VERSION_LEN: usize = 0x6C;
/// Longest job or table name: the record field is 0x40 bytes.
pub const MAX_NAME: usize = 0x40;

/// Text of every synthetic file, in the description and the version block.
pub const SYNTHETIC: &str = "bimmerscope testkit (synthetic, not BMW data)";

/// A section the writer can leave out (header pointer -1, like absent in a real file).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Uses,
    Tables,
    Jobs,
    Description,
    Version,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionSpec {
    pub bip_version: u32,
    /// "major.minor"; the reader prints it as `major.minor` again.
    pub revision: String,
    /// At most 0x40 bytes.
    pub author: String,
    /// At most 0x20 bytes.
    pub from: String,
    pub package: i32,
}

impl Default for VersionSpec {
    fn default() -> Self {
        Self {
            bip_version: 0x06_0000,
            revision: "1.0".into(),
            author: "bimmerscope testkit".into(),
            from: "synthetic".into(),
            package: 1,
        }
    }
}

/// One argument or result in a job's documentation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParamSpec {
    pub name: String,
    pub ty: String,
    pub comments: Vec<String>,
}

/// Description block entry of one job (`JOBNAME:` group).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JobDocSpec {
    pub comments: Vec<String>,
    pub args: Vec<ParamSpec>,
    pub results: Vec<ParamSpec>,
}

impl JobDocSpec {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn comment(mut self, text: &str) -> Self {
        self.comments.push(text.into());
        self
    }

    pub fn arg(mut self, name: &str, ty: &str, comment: &str) -> Self {
        self.args.push(param(name, ty, comment));
        self
    }

    pub fn result(mut self, name: &str, ty: &str, comment: &str) -> Self {
        self.results.push(param(name, ty, comment));
        self
    }
}

fn param(name: &str, ty: &str, comment: &str) -> ParamSpec {
    ParamSpec {
        name: name.into(),
        ty: ty.into(),
        comments: if comment.is_empty() {
            Vec::new()
        } else {
            vec![comment.into()]
        },
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableSpec {
    pub name: String,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

#[derive(Debug, Clone)]
pub struct SgbdBuilder {
    group: bool,
    name: String,
    array_size: u32,
    version: Option<VersionSpec>,
    uses: Vec<String>,
    jobs: Vec<(String, Vec<u8>)>,
    tables: Vec<TableSpec>,
    docs: Vec<(String, JobDocSpec)>,
    globals: Vec<(String, String)>,
    omit: Vec<Section>,
}

impl SgbdBuilder {
    fn new(group: bool, name: &str) -> Self {
        Self {
            group,
            name: name.into(),
            array_size: 1024,
            version: Some(VersionSpec::default()),
            uses: Vec::new(),
            jobs: Vec::new(),
            tables: Vec::new(),
            docs: Vec::new(),
            globals: vec![
                ("ECU".into(), name.to_ascii_uppercase()),
                ("ORIGIN".into(), SYNTHETIC.into()),
                ("ECUCOMMENT".into(), format!("{SYNTHETIC}: {name}")),
            ],
            omit: Vec::new(),
        }
    }

    /// A program file (`<name>.prg`): the jobs of one ECU variant.
    pub fn program(name: &str) -> Self {
        Self::new(false, name)
    }

    /// A group file (`<name>.grp`): kind word 0, selects the variant.
    pub fn group(name: &str) -> Self {
        Self::new(true, name)
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// File name with extension, lower case.
    pub fn file_name(&self) -> String {
        let ext = if self.group { "grp" } else { "prg" };
        format!("{}.{ext}", self.name.to_ascii_lowercase())
    }

    /// Raw value of header word 0x18. 0 reads back as 1024.
    pub fn array_size(mut self, size: u32) -> Self {
        self.array_size = size;
        self
    }

    pub fn version(mut self, version: VersionSpec) -> Self {
        self.version = Some(version);
        self
    }

    /// File name of a base file whose jobs are inherited (without extension).
    pub fn uses(mut self, name: &str) -> Self {
        self.uses.push(name.into());
        self
    }

    /// Adds a job. `code` is plain bytecode (see `asm::Asm`); the writer XORs it.
    pub fn job(mut self, name: &str, code: impl AsRef<[u8]>) -> Self {
        self.jobs.push((name.into(), code.as_ref().to_vec()));
        self
    }

    /// Adds a job and its description block entry.
    pub fn job_with_doc(self, name: &str, code: impl AsRef<[u8]>, doc: JobDocSpec) -> Self {
        self.job(name, code).doc(name, doc)
    }

    /// Description block entry for a job (also allowed for a name without code).
    pub fn doc(mut self, job: &str, doc: JobDocSpec) -> Self {
        self.docs.push((job.into(), doc));
        self
    }

    pub fn table(self, name: &str, columns: &[&str], rows: &[&[&str]]) -> Self {
        let rows = rows
            .iter()
            .map(|r| r.iter().map(|c| c.to_string()).collect())
            .collect();
        self.table_rows(name, columns, rows)
    }

    /// Like `table`, with rows built at run time.
    pub fn table_rows(mut self, name: &str, columns: &[&str], rows: Vec<Vec<String>>) -> Self {
        self.tables.push(TableSpec {
            name: name.into(),
            columns: columns.iter().map(|c| c.to_string()).collect(),
            rows,
        });
        self
    }

    /// Adds a global `KEY:value` line to the description block.
    pub fn global(mut self, key: &str, value: &str) -> Self {
        self.globals.push((key.into(), value.into()));
        self
    }

    /// Drops the default `ECU`, `ORIGIN` and `ECUCOMMENT` lines.
    pub fn no_default_globals(mut self) -> Self {
        self.globals.clear();
        self
    }

    /// Leaves a section out of the file (header pointer -1).
    pub fn omit(mut self, section: Section) -> Self {
        self.omit.push(section);
        self
    }

    fn has(&self, s: Section) -> bool {
        !self.omit.contains(&s)
    }

    fn description_text(&self) -> String {
        let mut t = String::new();
        for (k, v) in &self.globals {
            push_line(&mut t, k, v);
        }
        for (job, doc) in &self.docs {
            push_line(&mut t, "JOBNAME", job);
            for c in &doc.comments {
                push_line(&mut t, "JOBCOMMENT", c);
            }
            for (kind, list) in [("ARG", &doc.args), ("RESULT", &doc.results)] {
                for p in list {
                    push_line(&mut t, kind, &p.name);
                    push_line(&mut t, &format!("{kind}TYPE"), &p.ty);
                    for c in &p.comments {
                        push_line(&mut t, &format!("{kind}COMMENT"), c);
                    }
                }
            }
            t.push('\n');
        }
        t
    }

    /// The file bytes.
    pub fn build(&self) -> Vec<u8> {
        let mut f = vec![0u8; HEADER_LEN];
        f[..MAGIC.len()].copy_from_slice(MAGIC);
        let kind: i32 = if self.group { 0 } else { 1 };
        f[OFF_KIND..OFF_KIND + 4].copy_from_slice(&kind.to_le_bytes());
        f[OFF_ARRAY_SIZE..OFF_ARRAY_SIZE + 4].copy_from_slice(&self.array_size.to_le_bytes());
        for off in [OFF_USES, OFF_TABLES, OFF_JOBS, OFF_DESC, OFF_VERSION] {
            put_i32(&mut f, off, -1);
        }

        // Sections in file order. Each section is placed at the current end.
        if let (true, Some(v)) = (self.has(Section::Version), &self.version) {
            let at = f.len() as i32;
            put_i32(&mut f, OFF_VERSION, at);
            f.extend(xor(&version_block(v)));
        }

        if self.has(Section::Description) {
            let text = encode(&self.description_text());
            let at = f.len() as i32;
            put_i32(&mut f, OFF_DESC, at);
            f.extend((text.len() as i32).to_le_bytes());
            f.extend(xor(&text));
        }

        if self.has(Section::Uses) {
            let at = f.len() as i32;
            put_i32(&mut f, OFF_USES, at);
            f.extend((self.uses.len() as i32).to_le_bytes());
            for u in &self.uses {
                f.extend(xor(&record(u, USES_RECORD)));
            }
        }

        // Jobs and tables point forward, to the cell data and the code.
        let jobs_off = f.len();
        let jobs_len = 4 + self.jobs.len() * JOB_RECORD;
        let tables_off = jobs_off + if self.has(Section::Jobs) { jobs_len } else { 0 };
        let table_head = 4 + self.tables.len() * TABLE_RECORD;
        let cells: Vec<Vec<u8>> = self.tables.iter().map(table_cells).collect();
        let tables_len = if self.has(Section::Tables) {
            table_head + cells.iter().map(Vec::len).sum::<usize>()
        } else {
            0
        };
        let code_off = tables_off + tables_len;

        if self.has(Section::Jobs) {
            put_i32(&mut f, OFF_JOBS, jobs_off as i32);
            f.extend((self.jobs.len() as i32).to_le_bytes());
            let mut at = code_off;
            for (name, code) in &self.jobs {
                let mut rec = record(name, MAX_NAME);
                rec.extend((at as u32).to_le_bytes());
                f.extend(xor(&rec));
                at += code.len();
            }
        }

        if self.has(Section::Tables) {
            put_i32(&mut f, OFF_TABLES, tables_off as i32);
            // The table count is XOR-encoded, unlike the other counts.
            f.extend(xor(&(self.tables.len() as u32).to_le_bytes()));
            let mut at = tables_off + table_head;
            for (t, c) in self.tables.iter().zip(&cells) {
                let mut rec = record(&t.name, MAX_NAME);
                rec.extend((at as u32).to_le_bytes());
                rec.extend([0u8; 4]);
                rec.extend((t.columns.len() as u32).to_le_bytes());
                rec.extend((t.rows.len() as u32).to_le_bytes());
                f.extend(xor(&rec));
                at += c.len();
            }
            for c in &cells {
                f.extend(c);
            }
        }

        debug_assert_eq!(f.len(), code_off);
        for (_, code) in &self.jobs {
            f.extend(xor(code));
        }
        f
    }

    /// Writes the file into `dir` (created if needed) and returns its path.
    pub fn write_to(&self, dir: &Path) -> PathBuf {
        std::fs::create_dir_all(dir).expect("create ECU dir");
        let path = dir.join(self.file_name());
        std::fs::write(&path, self.build()).expect("write SGBD file");
        path
    }
}

fn push_line(t: &mut String, key: &str, value: &str) {
    assert!(
        !value.contains(['\n', '\r']),
        "description value with a line break: {value:?}"
    );
    t.push_str(key);
    t.push(':');
    t.push_str(value);
    t.push('\n');
}

fn put_i32(f: &mut [u8], off: usize, v: i32) {
    f[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

fn xor(b: &[u8]) -> Vec<u8> {
    b.iter().map(|x| x ^ XOR_KEY).collect()
}

/// Windows-1252 bytes of `s`. Panics for characters the encoding lacks.
pub fn encode(s: &str) -> Vec<u8> {
    let (bytes, _, errors) = encoding_rs::WINDOWS_1252.encode(s);
    assert!(!errors, "not Windows-1252: {s:?}");
    bytes.into_owned()
}

/// Fixed size record: text, zero padded. A text of exactly `size` bytes has no
/// terminator; the reader then takes all of it.
fn record(text: &str, size: usize) -> Vec<u8> {
    let mut b = encode(text);
    assert!(
        b.len() <= size,
        "name longer than its {size} byte record: {text:?}"
    );
    b.resize(size, 0);
    b
}

fn version_block(v: &VersionSpec) -> Vec<u8> {
    let mut b = vec![0u8; VERSION_LEN];
    b[0] = v.bip_version as u8;
    b[1] = (v.bip_version >> 8) as u8;
    b[2] = (v.bip_version >> 16) as u8;
    let (major, minor) = v
        .revision
        .split_once('.')
        .unwrap_or_else(|| panic!("revision must be major.minor: {:?}", v.revision));
    let major: i16 = major.parse().expect("revision major");
    let minor: i16 = minor.parse().expect("revision minor");
    b[0x04..0x06].copy_from_slice(&minor.to_le_bytes());
    b[0x06..0x08].copy_from_slice(&major.to_le_bytes());
    let author = record(&v.author, 0x40);
    b[0x08..0x48].copy_from_slice(&author);
    let from = record(&v.from, 0x20);
    b[0x48..0x68].copy_from_slice(&from);
    b[0x68..0x6C].copy_from_slice(&v.package.to_le_bytes());
    b
}

/// Cell data of one table: the header row, then the data rows, each cell a
/// XOR-encoded string closed by an encoded NUL.
fn table_cells(t: &TableSpec) -> Vec<u8> {
    let mut out = Vec::new();
    let mut cell = |s: &str| {
        let b = encode(s);
        assert!(!b.contains(&0), "NUL in table cell {s:?}");
        out.extend(xor(&b));
        out.push(XOR_KEY);
    };
    for c in &t.columns {
        cell(c);
    }
    for row in &t.rows {
        assert!(
            row.len() <= t.columns.len(),
            "row wider than the {} columns of {}",
            t.columns.len(),
            t.name
        );
        for i in 0..t.columns.len() {
            cell(row.get(i).map_or("", String::as_str));
        }
    }
    out
}
