#![allow(clippy::arithmetic_side_effects, clippy::needless_range_loop)]

use std::{collections::HashMap, ops::Range};

use blake2::{Blake2s256, Digest};
use kaspa_consensus_core::{
    Hash,
    config::params::MAINNET_PARAMS,
    hashing::sighash::SigHashReusedValuesUnsync,
    mass::{ComputeBudget, MassCalculator, ScriptUnits, transaction_estimated_serialized_size},
    subnets::SUBNETWORK_ID_NATIVE,
    tx::{
        ComputeCommit, CovenantBinding, GenesisCovenantGroup, MutableTransaction, ScriptPublicKey, Transaction, TransactionId,
        TransactionInput, TransactionOutpoint, TransactionOutput, UtxoEntry,
    },
};
use kaspa_txscript::{
    EngineCtx, TxScriptEngine, caches::Cache, covenants::CovenantsContext, opcodes::codes::*, pay_to_script_hash_script,
};
use kaspa_txscript_errors::TxScriptError;
use serde_json::Value;

const WIDTH: usize = 5;
pub const VALUE: u64 = 1_000_000_000;
pub const FEE: u64 = 50_000_000;
const GROUP_FIELDS: [&str; 5] = ["d", "e", "f", "a", "b"];

const P: u32 = (1 << 31) - 1;
type Q = [u32; 4];
type Pt = [u32; 2];
const ZERO: Q = [0; 4];
const ONE: Q = [1, 0, 0, 0];

fn madd(a: u32, b: u32) -> u32 {
    let r = a + b;
    if r >= P { r - P } else { r }
}
fn msub(a: u32, b: u32) -> u32 {
    madd(a, (P - b) % P)
}
fn mmul(a: u32, b: u32) -> u32 {
    (a as u64 * b as u64 % P as u64) as u32
}
fn mpow(mut b: u32, mut e: u64) -> u32 {
    let mut r = 1;
    while e > 0 {
        if e & 1 == 1 {
            r = mmul(r, b);
        }
        b = mmul(b, b);
        e >>= 1;
    }
    r
}
fn minv(a: u32) -> u32 {
    assert_ne!(a, 0, "inverse of zero");
    mpow(a, P as u64 - 2)
}
fn cmul([a, b]: Pt, [c, d]: Pt) -> Pt {
    [msub(mmul(a, c), mmul(b, d)), madd(mmul(a, d), mmul(b, c))]
}
fn qadd(a: Q, b: Q) -> Q {
    std::array::from_fn(|i| madd(a[i], b[i]))
}
fn qsub(a: Q, b: Q) -> Q {
    std::array::from_fn(|i| msub(a[i], b[i]))
}
fn qmul([a0, a1, a2, a3]: Q, [b0, b1, b2, b3]: Q) -> Q {
    let ac = cmul([a0, a1], [b0, b1]);
    let [e, f] = cmul([a2, a3], [b2, b3]);
    let ad = cmul([a0, a1], [b2, b3]);
    let bc = cmul([a2, a3], [b0, b1]);
    [madd(ac[0], msub(madd(e, e), f)), madd(ac[1], madd(madd(f, f), e)), madd(ad[0], bc[0]), madd(ad[1], bc[1])]
}
fn qinv(a: Q) -> Q {
    assert_ne!(a, ZERO, "inverse of zero");
    let (mut r, mut b, mut e) = (ONE, a, (P as u128).pow(4) - 2);
    while e > 0 {
        if e & 1 == 1 {
            r = qmul(r, b);
        }
        b = qmul(b, b);
        e >>= 1;
    }
    r
}
fn m(x: u32) -> Q {
    [x, 0, 0, 0]
}
fn im(a: Q) -> Q {
    [0, 0, a[2], a[3]]
}
fn conj([x, y]: Pt) -> Pt {
    [x, msub(0, y)]
}
fn double_x(x: u32) -> u32 {
    msub(madd(mmul(x, x), mmul(x, x)), 1)
}
fn gen_pt(log: u32) -> Pt {
    let mut g = [2, 1268011823];
    for _ in log..31 {
        g = cmul(g, g);
    }
    g
}
fn e4(x: u32) -> Vec<u8> {
    x.to_le_bytes().to_vec()
}
fn eq_(q: Q) -> Vec<u8> {
    q.iter().flat_map(|l| l.to_le_bytes()).collect()
}
fn ept(p: Pt) -> Vec<u8> {
    p.iter().flat_map(|l| l.to_le_bytes()).collect()
}

fn arr(v: &Value) -> &Vec<Value> {
    v.as_array().expect("array")
}
fn u(v: &Value) -> u32 {
    v.as_u64().expect("u32") as u32
}
fn us(v: &Value) -> Vec<u32> {
    arr(v).iter().map(u).collect()
}
fn qv(v: &Value) -> Q {
    us(v).try_into().expect("QM31")
}
fn hv(v: &Value) -> Vec<u8> {
    us(v).iter().flat_map(|w| w.to_le_bytes()).collect()
}

pub struct Proof {
    j: Value,
}
impl Proof {
    fn c(&self, k: &str) -> u32 {
        u(&self.j["config"][k])
    }
    fn p(&self, k: &str) -> &Value {
        &self.j["proof"][k]
    }
    fn dbg(&self, k: &str) -> &Value {
        &self.j["debug"][k]
    }
    fn n_cols(&self) -> [usize; 4] {
        us(&self.j["config"]["n_columns"]).iter().map(|&x| x as usize).collect::<Vec<_>>().try_into().unwrap()
    }
    fn fri_steps(&self) -> Vec<u32> {
        let (mut left, step) = (self.c("log_trace_size"), self.c("fold_step"));
        let mut steps = vec![];
        while left > 0 {
            steps.push(step.min(left));
            left -= step.min(left);
        }
        steps
    }
    fn leaf_order(&self, t: usize) -> Vec<usize> {
        let n = self.n_cols()[t];
        if t == 0 || t == 3 {
            return (0..n).collect();
        }
        let key = if t == 1 { "component_trace_columns" } else { "component_interaction_columns" };
        let sizes: Vec<u32> = us(&self.j["config"]["component_log_sizes"])
            .into_iter()
            .zip(us(&self.j["config"][key]))
            .flat_map(|(log, n)| std::iter::repeat_n(log, n as usize))
            .collect();
        assert_eq!(sizes.len(), n);
        let mut order: Vec<usize> = (0..n).collect();
        order.sort_by_key(|&c| (sizes[c], c));
        order
    }
    fn sample(&self, t: usize, col: usize, query: usize) -> u32 {
        u(&self.p("samples")[t][col][query])
    }
}

struct Response {
    group: usize,
    oods_value: Q,
    oods_offset: usize,
    trace: usize,
    col: usize,
}

struct Group {
    offset: Option<Pt>,
    a: Q,
    b: Q,
    d: Q,
    e: Q,
    f: Q,
}

#[derive(Clone, PartialEq, Debug)]
struct Slot {
    name: Option<String>,
    width: usize,
}

const FAIL_BASE: i64 = 1_000_000_000;

struct G {
    s: Vec<u8>,
    st: Vec<Slot>,
    debug: bool,
    checks: Vec<String>,
    sections: Vec<(&'static str, usize)>,
}

impl G {
    fn new(debug: bool, inputs: &[(&str, usize)]) -> Self {
        let st = inputs.iter().map(|(n, w)| Slot { name: Some(n.to_string()), width: *w }).collect();
        Self { s: vec![], st, debug, checks: vec![], sections: vec![] }
    }
    fn section(&mut self, name: &'static str) {
        self.sections.push((name, self.s.len()));
    }
    fn raw_num(s: &mut Vec<u8>, n: i64) {
        match n {
            0 => s.push(OpFalse),
            1..=16 => s.push(0x50 + n as u8),
            _ => {
                let mut b: Vec<u8> = n.to_le_bytes().into_iter().rev().skip_while(|&x| x == 0).collect();
                b.reverse();
                if b.last().unwrap() & 0x80 != 0 {
                    b.push(0);
                }
                Self::raw_data(s, &b);
            }
        }
    }
    fn raw_data(s: &mut Vec<u8>, d: &[u8]) {
        match d.len() {
            n @ 1..=75 => s.push(n as u8),
            n @ 76..=255 => s.extend([OpPushData1, n as u8]),
            n @ 256..=65535 => {
                s.push(OpPushData2);
                s.extend((n as u16).to_le_bytes())
            }
            n => {
                s.push(OpPushData4);
                s.extend((n as u32).to_le_bytes())
            }
        }
        s.extend_from_slice(d);
    }
    fn push(&mut self, width: usize) {
        self.st.push(Slot { name: None, width });
    }
    fn data(&mut self, d: &[u8]) {
        Self::raw_data(&mut self.s, d);
        self.push(d.len());
    }
    fn num(&mut self, n: i64) {
        Self::raw_num(&mut self.s, n);
        self.push(0);
    }
    fn op(&mut self, code: u8, pops: usize, push: Option<usize>) {
        self.s.push(code);
        assert!(self.st.len() >= pops, "stack underflow at {code:#x}");
        self.st.truncate(self.st.len() - pops);
        if let Some(w) = push {
            self.push(w);
        }
    }
    fn top(&self) -> &Slot {
        self.st.last().unwrap()
    }
    fn name(&mut self, n: &str) {
        assert!(self.st.iter().all(|s| s.name.as_deref() != Some(n)), "duplicate slot {n}");
        self.st.last_mut().unwrap().name = Some(n.to_string());
    }
    fn depth(&self, n: &str) -> usize {
        self.st.iter().rev().position(|s| s.name.as_deref() == Some(n)).unwrap_or_else(|| panic!("no slot {n}"))
    }
    fn pick(&mut self, n: &str) {
        let (d, w) = (self.depth(n), self.st[self.st.len() - 1 - self.depth(n)].width);
        match d {
            0 => self.op(OpDup, 0, Some(w)),
            1 => self.op(OpOver, 0, Some(w)),
            _ => {
                self.num(d as i64);
                self.op(OpPick, 1, Some(w));
            }
        }
    }
    fn take(&mut self, n: &str) {
        let d = self.depth(n);
        let idx = self.st.len() - 1 - d;
        let slot = self.st.remove(idx);
        match d {
            0 => {}
            1 => self.s.push(OpSwap),
            2 => self.s.push(OpRot),
            _ => {
                Self::raw_num(&mut self.s, d as i64);
                self.s.push(OpRoll);
            }
        }
        self.st.push(Slot { name: None, width: slot.width });
    }
    fn drop_slot(&mut self, n: &str) {
        self.take(n);
        self.op(OpDrop, 1, None);
    }
    fn roll(&mut self, depth: usize) {
        Self::raw_num(&mut self.s, depth as i64);
        self.s.push(OpRoll);
        let slot = self.st.remove(self.st.len() - 1 - depth);
        self.st.push(slot);
    }
    fn swap(&mut self) {
        self.s.push(OpSwap);
        let n = self.st.len();
        self.st.swap(n - 1, n - 2);
    }
    fn f(&mut self, code: u8) {
        let n = self.st.len();
        let w = self.st[n - 1].width.max(self.st[n - 2].width);
        self.op(code, 2, Some(w));
    }
    fn inv(&mut self, at: usize) {
        let w = self.top().width;
        self.read(at, w);
        self.s.push(OpTuck);
        self.push(w);
        self.f(OpFieldMul);
        self.num(1);
        self.num(w.min(8) as i64);
        self.op(OpNum2Bin, 2, Some(w.min(8)));
        if w > 8 {
            self.num(0);
            self.num(w as i64 - 8);
            self.op(OpNum2Bin, 2, Some(w - 8));
            self.cat();
        }
        self.check("claimed inverse");
    }
    fn cat(&mut self) {
        let n = self.st.len();
        let w = self.st[n - 1].width + self.st[n - 2].width;
        self.op(OpCat, 2, Some(w));
    }
    fn blake(&mut self) {
        self.op(OpBlake2s, 1, Some(32));
    }
    fn substr(&mut self, from: usize, to: usize) {
        self.num(from as i64);
        self.num(to as i64);
        self.op(OpSubstr, 3, Some(to - from));
    }
    fn read(&mut self, at: usize, len: usize) {
        self.num(at as i64);
        self.num((at + len) as i64);
        self.op(OpTxPayloadSubstr, 2, Some(len));
    }
    fn read_dyn(&mut self, len: usize) {
        self.op(OpDup, 0, Some(0));
        self.num(len as i64);
        self.op(OpAdd, 2, Some(0));
        self.op(OpTxPayloadSubstr, 2, Some(len));
    }
    fn widen(&mut self) {
        if self.top().width != 16 {
            self.data(&eq_(ZERO));
            self.f(OpFieldAdd);
        }
    }
    fn fail_branch(&mut self, label: String) {
        let id = self.checks.len() as i64;
        self.checks.push(label);
        Self::raw_num(&mut self.s, FAIL_BASE + 2 * id);
        Self::raw_num(&mut self.s, FAIL_BASE + 2 * id + 1);
        self.s.push(OpTxPayloadSubstr);
    }
    fn check(&mut self, label: &str) {
        if self.debug {
            self.op(OpEqual, 2, Some(0));
            self.op(OpNotIf, 1, None);
            self.fail_branch(label.to_string());
            self.s.push(OpEndIf);
        } else {
            self.op(OpEqualVerify, 2, None);
        }
    }
    fn check_num(&mut self, label: &str) {
        if self.debug {
            self.op(OpNumEqual, 2, Some(0));
            self.op(OpNotIf, 1, None);
            self.fail_branch(label.to_string());
            self.s.push(OpEndIf);
        } else {
            self.op(OpNumEqualVerify, 2, None);
        }
    }
    fn expect(&mut self, n: &str, bytes: &[u8]) {
        if self.debug {
            self.pick(n);
            self.data(bytes);
            self.check(&format!("expect {n}"));
        }
    }
    fn iff(&mut self, body: impl FnOnce(&mut G)) {
        self.op(OpIf, 1, None);
        let before = self.st.clone();
        body(self);
        assert_eq!(self.st, before, "branch must be stack-neutral");
        self.s.push(OpEndIf);
    }
    fn bit(&mut self, n: &str, i: u32) {
        self.pick(n);
        if i > 0 {
            self.num(1i64 << i);
            self.op(OpDiv, 2, Some(0));
        }
        self.num(2);
        self.op(OpMod, 2, Some(0));
    }
}

#[derive(Default)]
struct Payload {
    b: Vec<u8>,
}
impl Payload {
    fn put(&mut self, bytes: &[u8]) -> usize {
        self.b.extend_from_slice(bytes);
        self.b.len() - bytes.len()
    }
}

const GATE_RELATION_ID: u32 = 378353459;
const OUTPUT_START: u32 = 3;
const U_VAR_IDX: u32 = 2;
const POW_PREFIX: u32 = 0x12345678;

#[derive(Default, Clone, PartialEq, Debug)]
struct QueryLayout {
    leaf: [usize; 4],
    path: [usize; 4],
    deep: usize,
    fri_witness: Vec<usize>,
    fri_path: Vec<usize>,
    tw: Vec<usize>,
}

pub struct Built {
    pub redeem: Vec<u8>,
    pub payload: Vec<u8>,
    pub checks: Vec<String>,
}

pub struct Parts {
    digest: Vec<u8>,
    pub setup: Built,
    pub queries: Vec<Built>,
    batches: Vec<Range<usize>>,
    pub join: Vec<u8>,
    pub accepted: Vec<u8>,
    sections: Vec<(&'static str, usize)>,
    at: HashMap<&'static str, (usize, usize)>,
}

impl Parts {
    pub fn part(&self, k: usize) -> &Built {
        if k == 0 { &self.setup } else { &self.queries[k - 1] }
    }
    pub fn n_parts(&self) -> usize {
        1 + self.queries.len()
    }
}

pub fn build(pf: &Proof, debug: bool) -> Parts {
    let n_queries = pf.c("n_queries") as usize;
    let log_n = pf.c("log_eval_size");
    let log_blowup = pf.c("log_blowup");
    let n_cols = pf.n_cols();
    let steps = pf.fri_steps();
    let cumulative: Vec<bool> = arr(&pf.j["config"]["cumulative"]).iter().map(|b| b.as_bool().unwrap()).collect();

    let z = qv(pf.dbg("z"));
    let alpha = qv(pf.dbg("alpha"));
    let oods_x = qv(pf.dbg("oods_x"));
    let oods_y = qv(pf.dbg("oods_y"));
    let oqc = qv(pf.dbg("oods_quotient_coef"));
    let fri_alphas: Vec<Q> = arr(pf.dbg("fri_alphas")).iter().map(qv).collect();
    let query_bits: Vec<Vec<u32>> = arr(pf.dbg("query_bits")).iter().map(us).collect();
    let queries: Vec<usize> = (0..n_queries).map(|k| (0..log_n as usize).map(|b| (query_bits[b][k] as usize) << b).sum()).collect();

    let mut pl = Payload::default();

    let salt = pl.put(&eq_(qv(pf.p("channel_salt"))));
    let trace_root = pl.put(&hv(pf.p("trace_root")));
    let interaction_root = pl.put(&hv(pf.p("interaction_root")));
    let composition_root = pl.put(&hv(pf.p("composition_root")));
    let nonce = |k: &str| us(pf.p(k)).iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<u8>>();
    let interaction_nonce = pl.put(&nonce("interaction_pow_nonce"));
    let oods_nonce = pl.put(&nonce("oods_pow_nonce"));
    let claimed: Vec<Q> = arr(pf.p("claimed_sums")).iter().map(qv).collect();
    let claimed_off = pl.put(&claimed.iter().flat_map(|q| eq_(*q)).collect::<Vec<_>>());

    let oods_block = pl.b.len();
    let mut oods_offset: HashMap<(&str, usize), usize> = HashMap::new();
    for (key, name) in [("pre_at_oods", "pre"), ("trace_at_oods", "trace")] {
        for (k, v) in arr(pf.p(key)).iter().enumerate() {
            oods_offset.insert((name, k), pl.put(&eq_(qv(v))));
        }
    }
    for k in 0..n_cols[2] {
        if !pf.p("int_at_prev")[k].is_null() {
            oods_offset.insert(("intp", k), pl.put(&eq_(qv(&pf.p("int_at_prev")[k]))));
        }
        oods_offset.insert(("int", k), pl.put(&eq_(qv(&pf.p("int_at_oods")[k]))));
    }
    for (k, v) in arr(pf.p("comp_at_oods")).iter().enumerate() {
        oods_offset.insert(("comp", k), pl.put(&eq_(qv(v))));
    }
    let oods_len = pl.b.len() - oods_block;
    let oods_val = |name: &str, k: usize, pl: &Payload| -> Q {
        let o = oods_offset[&(name, k)];
        std::array::from_fn(|i| u32::from_le_bytes(pl.b[o + 4 * i..o + 4 * i + 4].try_into().unwrap()))
    };

    let output = hv(&pf.j["statement"]["output_digest"]);
    let alpha2 = qmul(alpha, alpha);
    let alpha3 = qmul(alpha2, alpha);
    let alpha4 = qmul(alpha3, alpha);
    let mut logup_terms = vec![];
    for i in 0..8 {
        let lo = u16::from_le_bytes(output[4 * i..4 * i + 2].try_into().unwrap()) as u32;
        let hi = u16::from_le_bytes(output[4 * i + 2..4 * i + 4].try_into().unwrap()) as u32;
        let c = qsub(
            qadd(qadd(qadd(m(GATE_RELATION_ID), qmul(m(OUTPUT_START + i as u32), alpha)), qmul(m(lo), alpha2)), qmul(m(hi), alpha3)),
            z,
        );
        logup_terms.push(qinv(c));
    }
    logup_terms.push(qinv(qsub(qadd(qadd(m(GATE_RELATION_ID), qmul(m(U_VAR_IDX), alpha)), alpha4), z)));
    let logup_total = claimed.iter().chain(&logup_terms).fold(ZERO, |acc, x| qadd(acc, *x));
    assert_eq!(logup_total, ZERO, "native LogUp sum");

    let ir = arr(&pf.j["composition_ir"]).clone();

    let exported: &Vec<Value> = arr(pf.dbg("oods_responses"));
    let mut group_keys: Vec<(u64, u64)> = vec![];
    let mut group_pts: Vec<(Q, Q)> = vec![];
    let mut responses: Vec<Response> = vec![];
    {
        let mut spec: Vec<(usize, usize, &str)> = vec![];
        spec.extend((0..n_cols[0]).map(|c| (0, c, "pre")));
        spec.extend((0..n_cols[1]).map(|c| (1, c, "trace")));
        for c in 0..n_cols[2] {
            if cumulative[c] {
                spec.extend([(2, c, "int"), (2, c, "intp"), (2, c, "int")]);
            } else {
                spec.push((2, c, "int"));
            }
        }
        spec.extend((0..n_cols[3]).map(|c| (3, c, "comp")));
        assert_eq!(spec.len(), exported.len(), "OODS response count");
        for ((t, c, name), e) in spec.into_iter().zip(exported) {
            assert_eq!((u(&e["trace"]) as usize, u(&e["col"]) as usize), (t, c));
            let key = (e["pt"][0].as_u64().unwrap(), e["pt"][1].as_u64().unwrap());
            let group = group_keys.iter().position(|k| *k == key).unwrap_or_else(|| {
                group_keys.push(key);
                group_pts.push((qv(&e["ptv"][0]), qv(&e["ptv"][1])));
                group_keys.len() - 1
            });
            responses.push(Response {
                group,
                oods_value: oods_val(name, c, &pl),
                oods_offset: oods_offset[&(name, c)],
                trace: t,
                col: c,
            });
        }
    }
    let mut groups: Vec<Group> = group_pts
        .iter()
        .map(|&(gx, gy)| {
            let offset = if (gx, gy) == (oods_x, oods_y) {
                None
            } else {
                let ox = qadd(qmul(gx, oods_x), qmul(gy, oods_y));
                let oy = qsub(qmul(gy, oods_x), qmul(gx, oods_y));
                assert!(ox[1..] == [0; 3] && oy[1..] == [0; 3], "sample point offset must be an M31 point");
                Some([ox[0], oy[0]])
            };
            let (d, e) = (im(gy), im(gx));
            Group { offset, a: ZERO, b: ZERO, d, e, f: qsub(qmul(d, gx), qmul(e, gy)) }
        })
        .collect();
    let mut mul_v = vec![ZERO; groups.len()];
    let mut p = [0, 0, P - 2, 0];
    for (i, r) in responses.iter().enumerate() {
        if i > 0 {
            p = qmul(p, oqc);
        }
        groups[r.group].a = qadd(groups[r.group].a, qmul(p, im(r.oods_value)));
        mul_v[r.group] = qadd(mul_v[r.group], qmul(p, r.oods_value));
    }
    for (gi, g) in groups.iter_mut().enumerate() {
        g.b = qsub(qmul(g.d, mul_v[gi]), qmul(g.a, group_pts[gi].1));
    }
    assert_ne!(groups.iter().fold(ONE, |acc, g| qmul(acc, g.d)), ZERO);

    let fri_roots: Vec<usize> = arr(pf.p("fri_roots")).iter().map(|r| pl.put(&hv(r))).collect();
    let last_layer = qv(&pf.p("fri_last_layer")[0]);
    let last_layer_off = pl.put(&eq_(last_layer));
    let fri_nonce = pl.put(&nonce("fri_pow_nonce"));
    let logup_hints = pl.put(&logup_terms.iter().flat_map(|q| eq_(*q)).collect::<Vec<_>>());
    let den_hint = pl.put(&eq_(qmul(qadd(ONE, oods_x), m(minv(2)))));
    let d_hint = pl.put(&eq_(qinv(groups.iter().fold(ONE, |acc, g| qmul(acc, g.d)))));
    let ir_hints = pl.put(&ir.iter().filter(|op| op["op"] == "hint").flat_map(|op| eq_(qv(&op["v"]))).collect::<Vec<_>>());

    let q_base = pl.b.len();
    let mut layout: Option<QueryLayout> = None;
    let mut stride = 0;
    let fri_input_expected: Vec<Q> = arr(pf.dbg("fri_input")).iter().map(qv).collect();
    for k in 0..n_queries {
        let start = pl.b.len();
        let rel = |o: usize| o - start;
        let mut ql = QueryLayout::default();
        let q = queries[k];
        let qx = u(&pf.dbg("query_x")[k]);
        let qy = u(&pf.dbg("query_y")[k]);
        for t in 0..4 {
            let leaf: Vec<u8> = pf.leaf_order(t).iter().flat_map(|&c| e4(pf.sample(t, c, k))).collect();
            ql.leaf[t] = rel(pl.put(&leaf));
            let path: Vec<u8> = arr(&pf.p("auth_paths")[t][k]).iter().flat_map(hv).collect();
            ql.path[t] = rel(pl.put(&path));
        }

        let mut s_acc = vec![ZERO; groups.len()];
        let mut p = [0, 0, P - 2, 0];
        for (i, r) in responses.iter().enumerate() {
            if i > 0 {
                p = qmul(p, oqc);
            }
            s_acc[r.group] = qadd(s_acc[r.group], qmul(p, m(pf.sample(r.trace, r.col, k))));
        }
        let mut fri_input = ZERO;
        let mut deep = vec![];
        for (g, s) in groups.iter().zip(&s_acc) {
            let num = qsub(qadd(qmul(g.a, m(qy)), g.b), qmul(g.d, *s));
            let den = qinv(qsub(qmul(g.d, m(qx)), qadd(qmul(g.e, m(qy)), g.f)));
            fri_input = qadd(fri_input, qmul(num, den));
            deep.extend(eq_(den));
        }
        ql.deep = rel(pl.put(&deep));
        assert_eq!(fri_input, fri_input_expected[k], "native DEEP quotient, query {k}");

        let mut cur = fri_input;
        let mut shift = 0u32;
        let mut base: Pt = [qx, qy];
        let mut n_doubles = 0;
        for (l, &step) in steps.iter().enumerate() {
            let bits_l: Vec<u32> = (0..step).map(|i| ((q >> (shift + i)) & 1) as u32).collect();
            if l == 0 {
                if bits_l[0] == 1 {
                    base = conj(base);
                }
                for (i, &b) in bits_l.iter().enumerate().skip(1) {
                    if b == 1 {
                        base = cmul(base, conj(gen_pt(i as u32)));
                    }
                }
            } else {
                for _ in 0..n_doubles {
                    base = cmul(base, base);
                }
                for (i, &b) in bits_l.iter().enumerate() {
                    if b == 1 {
                        base = cmul(base, conj(gen_pt(i as u32 + 1)));
                    }
                }
            }
            let twiddles = fri_twiddles(base, step, l == 0);
            let skip = if l == 0 { 2 } else { 1 };
            let hints = twiddles[0].iter().step_by(skip).chain(twiddles[1..].iter().flatten());
            ql.tw.push(rel(pl.put(&hints.flat_map(|t| e4(*t)).collect::<Vec<_>>())));
            n_doubles = if l == 0 { step - 1 } else { step };

            let witness: Vec<Q> = arr(&pf.p("fri_witness")[l][k]).iter().map(qv).collect();
            let pos = (q >> shift) & ((1 << step) - 1);
            assert_eq!(witness[pos], cur, "native FRI coset check, query {k} layer {l}");
            ql.fri_witness.push(rel(pl.put(&witness.iter().flat_map(|q| eq_(*q)).collect::<Vec<_>>())));
            ql.fri_path.push(rel(pl.put(&arr(&pf.p("fri_auth_paths")[l][k]).iter().flat_map(hv).collect::<Vec<_>>())));

            let mut values = witness;
            let mut a = fri_alphas[l];
            for tws in &twiddles {
                values = (0..tws.len())
                    .map(|j| {
                        let (even, odd) = (values[2 * j], values[2 * j + 1]);
                        qadd(qadd(even, odd), qmul(a, qmul(qsub(even, odd), m(tws[j]))))
                    })
                    .collect();
                a = qmul(a, a);
            }
            cur = values[0];
            shift += step;
        }
        assert_eq!(cur, last_layer, "native FRI last layer, query {k}");

        let size = pl.b.len() - start;
        match &layout {
            None => {
                layout = Some(ql);
                stride = size;
            }
            Some(first) => assert!(*first == ql && stride == size, "query blocks must share one layout"),
        }
    }
    let ql = layout.unwrap();

    let config12: Vec<u8> =
        std::iter::once(log_blowup as u8).chain(us(&pf.j["config"]["component_log_sizes"]).iter().map(|&x| x as u8)).collect();
    assert_eq!(config12.len(), 12);
    let root_bytes = hv(&pf.j["statement"]["preprocessed_root"]);

    assert!(interaction_root == trace_root + 32 && composition_root == trace_root + 64, "commitment roots must be adjacent");
    assert!(fri_roots.iter().enumerate().all(|(l, &o)| o == fri_roots[0] + 32 * l), "FRI roots must be adjacent");
    let n_layers = fri_roots.len();
    let mut alphas: Vec<(String, Q)> = vec![];
    for (l, &step) in steps.iter().enumerate() {
        let mut a = fri_alphas[l];
        for f in 0..step {
            alphas.push((format!("fa{l}_{f}"), a));
            a = qmul(a, a);
        }
    }
    let mut ctx = root_bytes.clone();
    ctx.extend_from_slice(&pl.b[trace_root..trace_root + 96]);
    ctx.extend_from_slice(&pl.b[fri_roots[0]..fri_roots[0] + 32 * n_layers]);
    let c_last = ctx.len();
    ctx.extend(eq_(last_layer));
    let c_oqc = ctx.len();
    ctx.extend(eq_(oqc));
    let c_alpha = ctx.len();
    for (_, a) in &alphas {
        ctx.extend(eq_(*a));
    }
    let c_groups = ctx.len();
    for grp in &groups {
        for v in [grp.d, grp.e, grp.f, grp.a, grp.b] {
            ctx.extend(eq_(v));
        }
    }
    let c_pos = ctx.len();
    for &q in &queries {
        ctx.extend((q as u32).to_le_bytes());
    }
    let (c_trace, c_fri) = (32, 128);
    let digest = Blake2s256::digest(&ctx).to_vec();

    let batches: Vec<Range<usize>> = (0..n_queries).step_by(WIDTH).map(|s| s..(s + WIDTH).min(n_queries)).collect();
    let accepted = accepted_redeem(&root_bytes, &output);
    let join = join_redeem(&spk_bytes(&pay_to_script_hash_script(&accepted)), 1 + batches.len());
    let successor_spk = spk_bytes(&pay_to_script_hash_script(&join));

    let mut g = G::new(debug, &[]);
    define_m31_tower(&mut g);
    g.data(&root_bytes);
    g.name("root");
    g.data(&output);
    g.name("output");
    g.data(&digest);
    g.name("T");
    let mut n_draws = 0u32;

    g.data(&[0; 32]);
    g.name("D");
    let mix = |g: &mut G, n_draws: &mut u32| {
        g.take("D");
        g.swap();
        g.cat();
        g.blake();
        g.name("D");
        *n_draws = 0;
    };
    let draw_u32s = |g: &mut G, n_draws: &mut u32| {
        g.pick("D");
        let mut d = n_draws.to_le_bytes().to_vec();
        d.push(0);
        g.data(&d);
        g.cat();
        g.blake();
        *n_draws += 1;
    };
    let draw_qm31 = |g: &mut G, n_draws: &mut u32| {
        draw_u32s(g, n_draws);
        g.name("H");
        for i in 0..4 {
            for (word, double) in [(2 * i, false), (2 * i + 1, true)] {
                g.pick("H");
                g.substr(4 * word, 4 * word + 4);
                g.data(&[0]);
                g.cat();
                if double {
                    g.op(OpDup, 0, Some(0));
                    g.op(OpAdd, 2, Some(0));
                    g.op(OpAdd, 2, Some(0));
                }
            }
            g.num(P as i64);
            g.op(OpMod, 2, Some(0));
            g.num(4);
            g.op(OpNum2Bin, 2, Some(4));
            if i > 0 {
                g.cat();
            }
        }
        g.drop_slot("H");
    };
    let pow = |g: &mut G, n_draws: &mut u32, bits: u32, nonce_off: usize| {
        g.data(&POW_PREFIX.to_le_bytes());
        g.pick("D");
        g.cat();
        g.data(&bits.to_le_bytes());
        g.cat();
        g.blake();
        g.read(nonce_off, 8);
        g.cat();
        g.blake();
        g.substr(0, 4);
        g.data(&[0]);
        g.cat();
        g.num(1i64 << bits);
        g.op(OpMod, 2, Some(0));
        g.num(0);
        g.check_num("proof of work");
        g.read(nonce_off, 8);
        mix(g, n_draws);
    };

    g.read(salt, 16);
    mix(&mut g, &mut n_draws);
    let fri_words: Vec<u8> =
        [pf.c("pow_bits"), log_blowup, n_queries as u32, 0, pf.c("fold_step")].iter().flat_map(|w| w.to_le_bytes()).collect();
    g.data(&fri_words);
    mix(&mut g, &mut n_draws);
    g.pick("root");
    mix(&mut g, &mut n_draws);
    g.data(&config12);
    g.pick("root");
    g.cat();
    g.blake();
    if debug {
        g.op(OpDup, 0, Some(32));
        g.data(&hv(&pf.j["statement"]["circuit_hash"]));
        g.check("circuit hash");
    }
    mix(&mut g, &mut n_draws);
    g.pick("output");
    mix(&mut g, &mut n_draws);
    g.read(trace_root, 32);
    mix(&mut g, &mut n_draws);
    pow(&mut g, &mut n_draws, pf.c("interaction_pow_bits"), interaction_nonce);
    draw_qm31(&mut g, &mut n_draws);
    g.name("z");
    draw_qm31(&mut g, &mut n_draws);
    g.name("alpha");
    g.expect("z", &eq_(z));
    g.expect("alpha", &eq_(alpha));

    g.pick("alpha");
    g.pick("alpha");
    g.f(OpFieldMul);
    g.name("a2");
    g.pick("a2");
    g.pick("alpha");
    g.f(OpFieldMul);
    g.name("a3");
    g.data(&eq_(ZERO));
    g.name("sum");
    for i in 0..9usize {
        g.data(&e4(GATE_RELATION_ID));
        g.pick("alpha");
        g.data(&e4(if i < 8 { OUTPUT_START + i as u32 } else { U_VAR_IDX }));
        g.f(OpFieldMul);
        g.f(OpFieldAdd);
        if i < 8 {
            for (half, power) in [(0, "a2"), (2, "a3")] {
                g.pick("output");
                g.substr(4 * i + half, 4 * i + half + 2);
                g.data(&[0, 0]);
                g.cat();
                g.pick(power);
                g.f(OpFieldMul);
                g.f(OpFieldAdd);
            }
        } else {
            g.pick("a3");
            g.pick("alpha");
            g.f(OpFieldMul);
            g.f(OpFieldAdd);
        }
        g.pick("z");
        g.f(OpFieldSub);
        g.inv(logup_hints + 16 * i);
        g.take("sum");
        g.f(OpFieldAdd);
        g.name("sum");
    }
    for c in 0..claimed.len() {
        g.take("sum");
        g.read(claimed_off + 16 * c, 16);
        g.f(OpFieldAdd);
        g.name("sum");
    }
    g.take("sum");
    g.data(&eq_(ZERO));
    g.check("logup sum");
    g.drop_slot("a2");
    g.drop_slot("a3");

    g.read(claimed_off, 16 * claimed.len());
    mix(&mut g, &mut n_draws);
    g.read(interaction_root, 32);
    mix(&mut g, &mut n_draws);
    draw_qm31(&mut g, &mut n_draws);
    g.name("coeff");
    g.read(composition_root, 32);
    mix(&mut g, &mut n_draws);
    pow(&mut g, &mut n_draws, pf.c("oods_pow_bits"), oods_nonce);

    draw_qm31(&mut g, &mut n_draws);
    g.name("t");
    g.pick("t");
    g.pick("t");
    g.f(OpFieldMul);
    g.name("t2");
    g.pick("t2");
    g.data(&eq_(ONE));
    g.f(OpFieldAdd);
    g.inv(den_hint);
    g.name("den_inv");
    g.data(&eq_(ONE));
    g.take("t2");
    g.f(OpFieldSub);
    g.pick("den_inv");
    g.f(OpFieldMul);
    g.name("px");
    g.pick("t");
    g.take("t");
    g.f(OpFieldAdd);
    g.take("den_inv");
    g.f(OpFieldMul);
    g.name("py");
    g.expect("px", &eq_(oods_x));
    g.expect("py", &eq_(oods_y));
    g.read(oods_block, oods_len);
    mix(&mut g, &mut n_draws);

    g.section("transcript, proof-of-work, LogUp, OODS point");
    emit_ir(&mut g, &ir, &oods_offset, claimed_off, ir_hints);

    g.section("composition check (translated circuit gates)");
    draw_qm31(&mut g, &mut n_draws);
    g.name("oqc");
    g.expect("oqc", &eq_(oqc));
    for (l, &root) in fri_roots.iter().enumerate() {
        g.read(root, 32);
        mix(&mut g, &mut n_draws);
        draw_qm31(&mut g, &mut n_draws);
        g.name(&format!("fa{l}_0"));
        g.expect(&format!("fa{l}_0"), &eq_(fri_alphas[l]));
        for f in 1..steps[l] {
            g.pick(&format!("fa{l}_{}", f - 1));
            g.op(OpDup, 0, Some(16));
            g.f(OpFieldMul);
            g.name(&format!("fa{l}_{f}"));
        }
    }
    g.read(last_layer_off, 16);
    mix(&mut g, &mut n_draws);
    pow(&mut g, &mut n_draws, pf.c("pow_bits"), fri_nonce);
    for i in 0..n_queries.div_ceil(8) {
        draw_u32s(&mut g, &mut n_draws);
        if i > 0 {
            g.cat();
        }
    }
    g.name("QW");
    g.drop_slot("D");
    for k in 0..n_queries {
        g.pick("QW");
        g.substr(4 * k, 4 * k + 4);
        g.data(&[0]);
        g.cat();
        g.num(1i64 << log_n);
        g.op(OpMod, 2, Some(0));
        g.num(4);
        g.op(OpNum2Bin, 2, Some(4));
        if k > 0 {
            g.cat();
        }
    }
    g.name("pos");
    g.drop_slot("QW");

    g.section("FRI commitments, query draws");
    for (gi, grp) in groups.iter().enumerate() {
        match grp.offset {
            None => {
                g.pick("px");
                g.name(&format!("gx{gi}"));
                g.pick("py");
                g.name(&format!("gy{gi}"));
            }
            Some([cx, cy]) => {
                g.pick("px");
                g.data(&e4(cx));
                g.f(OpFieldMul);
                g.pick("py");
                g.data(&e4(cy));
                g.f(OpFieldMul);
                g.f(OpFieldSub);
                g.name(&format!("gx{gi}"));
                g.pick("px");
                g.data(&e4(cy));
                g.f(OpFieldMul);
                g.pick("py");
                g.data(&e4(cx));
                g.f(OpFieldMul);
                g.f(OpFieldAdd);
                g.name(&format!("gy{gi}"));
            }
        }
        for (src, dst) in [("gy", "d"), ("gx", "e")] {
            g.data(&[0; 8]);
            g.pick(&format!("{src}{gi}"));
            g.substr(8, 16);
            g.cat();
            g.name(&format!("{dst}{gi}"));
        }
        g.pick(&format!("d{gi}"));
        g.pick(&format!("gx{gi}"));
        g.f(OpFieldMul);
        g.pick(&format!("e{gi}"));
        g.pick(&format!("gy{gi}"));
        g.f(OpFieldMul);
        g.f(OpFieldSub);
        g.name(&format!("f{gi}"));
        g.data(&eq_(ZERO));
        g.name(&format!("a{gi}"));
        g.data(&eq_(ZERO));
        g.name(&format!("mv{gi}"));
    }
    g.data(&eq_([0, 0, P - 2, 0]));
    g.name("p");
    for (i, r) in responses.iter().enumerate() {
        if i > 0 {
            g.take("p");
            g.pick("oqc");
            g.f(OpFieldMul);
            g.name("p");
        }
        g.read(oods_block + (r.oods_offset - oods_block), 16);
        g.name("v");
        g.take(&format!("a{}", r.group));
        g.data(&[0; 8]);
        g.pick("v");
        g.substr(8, 16);
        g.cat();
        g.pick("p");
        g.f(OpFieldMul);
        g.f(OpFieldAdd);
        g.name(&format!("a{}", r.group));
        g.take(&format!("mv{}", r.group));
        g.take("v");
        g.pick("p");
        g.f(OpFieldMul);
        g.f(OpFieldAdd);
        g.name(&format!("mv{}", r.group));
    }
    g.drop_slot("p");
    for gi in 0..groups.len() {
        g.pick(&format!("d{gi}"));
        g.take(&format!("mv{gi}"));
        g.f(OpFieldMul);
        g.pick(&format!("a{gi}"));
        g.take(&format!("gy{gi}"));
        g.f(OpFieldMul);
        g.f(OpFieldSub);
        g.name(&format!("b{gi}"));
        g.drop_slot(&format!("gx{gi}"));
    }
    g.data(&eq_(ONE));
    for gi in 0..groups.len() {
        g.pick(&format!("d{gi}"));
        g.f(OpFieldMul);
    }
    g.inv(d_hint);
    g.op(OpDrop, 1, None);
    for n in ["px", "py", "coeff", "z", "alpha"] {
        g.drop_slot(n);
    }

    g.section("DEEP coefficients per sample point");
    g.pick("root");
    g.read(trace_root, 96);
    g.cat();
    g.read(fri_roots[0], 32 * n_layers);
    g.cat();
    g.read(last_layer_off, 16);
    g.cat();
    g.pick("oqc");
    g.cat();
    for (n, _) in &alphas {
        g.pick(n);
        g.cat();
    }
    for gi in 0..groups.len() {
        for v in GROUP_FIELDS {
            g.pick(&format!("{v}{gi}"));
            g.cat();
        }
    }
    g.take("pos");
    g.cat();
    g.blake();
    g.take("T");
    g.check("context digest");
    drop_all(&mut g);
    successor(&mut g, &successor_spk);
    g.section("context digest and successor");
    let setup = Built { redeem: g.s, payload: pl.b[..q_base].to_vec(), checks: g.checks };
    let sections = g.sections;

    let n_groups = groups.len();
    let leaf_pos: Vec<Vec<usize>> = (0..4)
        .map(|t| {
            let order = pf.leaf_order(t);
            let mut pos = vec![0; order.len()];
            for (i, &c) in order.iter().enumerate() {
                pos[c] = i;
            }
            pos
        })
        .collect();
    let mut group_samples: Vec<Vec<(usize, usize)>> = vec![vec![]; n_groups];
    for (i, r) in responses.iter().enumerate() {
        group_samples[r.group].push((i, ql.leaf[r.trace] + 4 * leaf_pos[r.trace][r.col]));
    }
    let mut exps = std::collections::BTreeSet::new();
    for s in &group_samples {
        exps.insert(s[0].0);
        exps.extend(s.windows(2).map(|w| w[1].0 - w[0].0));
    }
    exps.remove(&0);
    let pw = |e: usize| format!("oqc^{e}");
    let emit_query = |g: &mut G, k: usize, qb: usize| {
        g.read(c_pos + 4 * k, 4);
        g.name("q");
        g.data(&ept(gen_pt(log_n + 1)));
        g.name("P");
        for i in 1..log_n {
            g.bit("q", i);
            g.iff(|g| {
                g.take("P");
                g.data(&ept(gen_pt(i)));
                g.f(OpFieldMul);
                g.name("P");
            });
        }
        g.bit("q", 0);
        g.iff(|g| conj_top(g, "P"));
        if debug {
            g.pick("P");
            g.data(&ept([u(&pf.dbg("query_x")[k]), u(&pf.dbg("query_y")[k])]));
            g.check("query point");
        }

        for t in 0..4 {
            g.num(0);
            g.read(qb + ql.leaf[t], 4 * n_cols[t]);
            g.blake();
            g.pick("q");
            merkle_path(g, qb + ql.path[t], log_n);
            match t {
                0 => g.pick("root"),
                _ => g.read(c_trace + 32 * (t - 1), 32),
            }
            g.check(&format!("trace tree {t} root"));
        }

        g.pick("P");
        g.substr(0, 4);
        g.name("qx");
        g.pick("P");
        g.substr(4, 8);
        g.name("qy");
        g.data(&eq_(ZERO));
        g.name("cur");
        for (gi, samples) in group_samples.iter().enumerate() {
            let &(mut e, off) = samples.last().unwrap();
            g.read(qb + off, 4);
            for &(next, off) in samples.iter().rev().skip(1) {
                g.pick(&pw(e - next));
                g.f(OpFieldMul);
                g.read(qb + off, 4);
                g.f(OpFieldAdd);
                e = next;
            }
            if e != 0 {
                g.pick(&pw(e));
                g.f(OpFieldMul);
            }
            g.pick("p0");
            g.f(OpFieldMul);
            g.name(&format!("S{gi}"));
            g.pick(&format!("d{gi}"));
            g.pick("qx");
            g.f(OpFieldMul);
            g.pick(&format!("e{gi}"));
            g.pick("qy");
            g.f(OpFieldMul);
            g.pick(&format!("f{gi}"));
            g.f(OpFieldAdd);
            g.f(OpFieldSub);
            g.inv(qb + ql.deep + 16 * gi);
            g.pick(&format!("a{gi}"));
            g.pick("qy");
            g.f(OpFieldMul);
            g.pick(&format!("b{gi}"));
            g.f(OpFieldAdd);
            g.pick(&format!("d{gi}"));
            g.take(&format!("S{gi}"));
            g.f(OpFieldMul);
            g.f(OpFieldSub);
            g.f(OpFieldMul);
            g.take("cur");
            g.f(OpFieldAdd);
            g.name("cur");
        }
        g.drop_slot("qx");
        g.drop_slot("qy");
        if debug {
            g.pick("cur");
            g.data(&eq_(fri_input_expected[k]));
            g.check("FRI input");
        }

        g.take("P");
        g.name("B");
        let mut shift = 0u32;
        let mut n_doubles = 0;
        for (l, &step) in steps.iter().enumerate() {
            if l == 0 {
                g.bit("q", 0);
                g.iff(|g| conj_top(g, "B"));
                for i in 1..step {
                    g.bit("q", i);
                    g.iff(|g| {
                        g.take("B");
                        g.data(&ept(conj(gen_pt(i))));
                        g.f(OpFieldMul);
                        g.name("B");
                    });
                }
            } else {
                if n_doubles == 0 {
                    g.take("B");
                    g.name("B");
                }
                for _ in 0..n_doubles {
                    g.take("B");
                    g.op(OpDup, 0, Some(8));
                    g.f(OpFieldMul);
                    g.name("B");
                }
                for i in 0..step {
                    g.bit("q", shift + i);
                    g.iff(|g| {
                        g.take("B");
                        g.data(&ept(conj(gen_pt(i + 1))));
                        g.f(OpFieldMul);
                        g.name("B");
                    });
                }
            }
            n_doubles = if l == 0 { step - 1 } else { step };
            emit_twiddles(g, step, l == 0, qb + ql.tw[l]);

            g.pick("q");
            if shift > 0 {
                g.num(1i64 << shift);
                g.op(OpDiv, 2, Some(0));
            }
            g.num(1i64 << step);
            g.op(OpMod, 2, Some(0));
            g.num(16);
            g.op(OpMul, 2, Some(0));
            g.num((qb + ql.fri_witness[l]) as i64);
            g.op(OpAdd, 2, Some(0));
            g.read_dyn(16);
            g.take("cur");
            g.check("FRI coset value");

            let n = 1usize << step;
            let packed = step > 1 && log_n - shift >= 2;
            let leaves = if packed { n / 4 } else { n };
            g.num(0);
            for c in 0..leaves {
                g.read(qb + ql.fri_witness[l] + 16 * (n / leaves) * c, 16 * (n / leaves));
                g.blake();
            }
            let mut width = leaves;
            while width > 1 {
                for pair in 0..width / 2 {
                    g.roll(width - 1 - pair);
                    g.roll(width - 1 - pair);
                    g.cat();
                    g.blake();
                }
                width /= 2;
            }
            g.pick("q");
            g.num(1i64 << (shift + step));
            g.op(OpDiv, 2, Some(0));
            merkle_path(g, qb + ql.fri_path[l], log_n - shift - step);
            g.read(c_fri + 32 * l, 32);
            g.check(&format!("FRI layer {l} root"));

            for j in 0..n {
                g.read(qb + ql.fri_witness[l] + 16 * j, 16);
            }
            let mut len = n;
            for f in 0..step as usize {
                for j in (0..len / 2).rev() {
                    g.op(OpOver, 0, Some(16));
                    g.op(OpOver, 0, Some(16));
                    g.f(OpFieldAdd);
                    g.op(OpRot, 0, None);
                    g.op(OpRot, 0, None);
                    let n_st = g.st.len();
                    g.st[n_st - 3..].rotate_left(1);
                    g.st[n_st - 3..].rotate_left(1);
                    g.f(OpFieldSub);
                    g.pick(&format!("tw{f}_{j}"));
                    g.f(OpFieldMul);
                    g.pick(&format!("fa{l}_{f}"));
                    g.f(OpFieldMul);
                    g.f(OpFieldAdd);
                    g.op(OpToAltStack, 1, None);
                }
                for _ in 0..len / 2 {
                    g.s.push(OpFromAltStack);
                    g.push(16);
                }
                len /= 2;
            }
            g.name("cur");
            drop_twiddles(g);
            shift += step;
        }
        g.read(c_last, 16);
        g.take("cur");
        g.check("FRI last layer");
        g.drop_slot("B");
        g.drop_slot("q");
    };

    let query_parts: Vec<Built> = batches
        .iter()
        .map(|batch| {
            let mut g = G::new(debug, &[]);
            define_m31_tower(&mut g);
            g.data(&digest);
            g.name("T");
            g.read(0, ctx.len());
            g.blake();
            g.take("T");
            g.check("context digest");
            g.read(0, 32);
            g.name("root");
            g.read(c_oqc, 16);
            g.name(&pw(1));
            let top_bit = exps.last().unwrap().ilog2();
            for b in 1..=top_bit {
                g.pick(&pw(1 << (b - 1)));
                g.op(OpDup, 0, Some(16));
                g.f(OpFieldMul);
                g.name(&pw(1 << b));
            }
            for &e in exps.iter().filter(|e| !e.is_power_of_two()) {
                let mut bits = (0..=top_bit).map(|b| 1usize << b).filter(|b| e & b != 0);
                g.pick(&pw(bits.next().unwrap()));
                for b in bits {
                    g.pick(&pw(b));
                    g.f(OpFieldMul);
                }
                g.name(&pw(e));
            }
            for b in 0..=top_bit {
                if !exps.contains(&(1 << b)) {
                    g.drop_slot(&pw(1 << b));
                }
            }
            g.data(&eq_([0, 0, P - 2, 0]));
            g.name("p0");
            for (i, (n, _)) in alphas.iter().enumerate() {
                g.read(c_alpha + 16 * i, 16);
                g.name(n);
            }
            for gi in 0..n_groups {
                for (j, v) in GROUP_FIELDS.iter().enumerate() {
                    g.read(c_groups + 80 * gi + 16 * j, 16);
                    g.name(&format!("{v}{gi}"));
                }
            }
            let mut payload = ctx.clone();
            for k in batch.clone() {
                let qb = payload.len();
                payload.extend_from_slice(&pl.b[q_base + k * stride..q_base + (k + 1) * stride]);
                emit_query(&mut g, k, qb);
            }
            drop_all(&mut g);
            successor(&mut g, &successor_spk);
            Built { redeem: g.s, payload, checks: g.checks }
        })
        .collect();

    let qb0 = ctx.len();
    let fri_sibling = ql.fri_witness[1] + 16 * (((queries[0] >> steps[0]) & ((1 << steps[1]) - 1)) ^ 1);
    let at = HashMap::from([
        ("interaction pow nonce", (0, interaction_nonce)),
        ("claimed sum", (0, claimed_off)),
        ("trace value at OODS", (0, oods_offset[&("trace", 0)])),
        ("last layer", (0, last_layer_off)),
        ("context", (1, c_oqc)),
        ("trace leaf", (1, qb0 + ql.leaf[1])),
        ("trace path", (1, qb0 + ql.path[2])),
        ("interaction leaf", (1, qb0 + ql.leaf[2])),
        ("FRI witness", (1, qb0 + fri_sibling)),
        ("FRI path", (1, qb0 + ql.fri_path[0])),
        ("composition leaf", (1, qb0 + ql.leaf[3])),
        ("DEEP inverse", (1, qb0 + ql.deep)),
    ]);
    Parts { digest, setup, queries: query_parts, batches, join, accepted, sections, at }
}

fn conj_top(g: &mut G, n: &str) {
    g.take(n);
    g.op(OpDup, 0, Some(8));
    g.substr(0, 4);
    g.swap();
    g.substr(4, 8);
    g.data(&e4(0));
    g.swap();
    g.f(OpFieldSub);
    g.cat();
    g.name(n);
}

fn merkle_path(g: &mut G, at: usize, depth: u32) {
    if depth == 0 {
        g.op(OpDrop, 1, None);
        g.op(OpNip, 2, Some(32));
        return;
    }
    g.read(at, 32 * depth as usize);
    g.swap();
    g.num(depth as i64);
    g.num(1);
    g.op(OpMerkleFold, 6, Some(32));
}

fn fri_twiddles(base: Pt, step: u32, circle: bool) -> Vec<Vec<u32>> {
    if circle && step == 1 {
        return vec![vec![minv(base[1])]];
    }
    let log = if circle { step - 1 } else { step };
    let coset = half_coset(base, log);
    let mut twiddles = vec![];
    let mut xs: Vec<u32> = coset.iter().map(|p| p[0]).collect();
    if circle {
        let ys: Vec<u32> = coset.iter().map(|p| minv(p[1])).collect();
        twiddles.push(ys.iter().flat_map(|y| [*y, msub(0, *y)]).collect());
    }
    let folds = if circle { step - 1 } else { step };
    for f in 0..folds {
        let inv: Vec<u32> = xs.iter().map(|x| minv(*x)).collect();
        twiddles.push(inv);
        if f != folds - 1 {
            xs = xs.iter().step_by(2).map(|x| double_x(*x)).collect();
        }
    }
    twiddles
}

fn half_coset(base: Pt, log_size: u32) -> Vec<Pt> {
    let g = gen_pt(log_size);
    let mut pts = vec![base];
    for _ in 1..(1usize << (log_size - 1)) {
        let last = *pts.last().unwrap();
        pts.push(cmul(last, g));
    }
    let bits = log_size - 1;
    let mut out = pts.clone();
    for (i, p) in pts.iter().enumerate() {
        let r = if bits == 0 { 0 } else { i.reverse_bits() >> (usize::BITS - bits) };
        out[r] = *p;
    }
    out
}

fn emit_twiddles(g: &mut G, step: u32, circle: bool, mut at: usize) {
    if circle && step == 1 {
        g.pick("B");
        g.substr(4, 8);
        g.inv(at);
        g.name("tw0_0");
        return;
    }
    let log = if circle { step - 1 } else { step };
    let n_pts = 1usize << (log - 1);
    let generator = gen_pt(log);
    g.pick("B");
    g.name("hc0");
    for i in 1..n_pts {
        g.pick(&format!("hc{}", i - 1));
        g.data(&ept(generator));
        g.f(OpFieldMul);
        g.name(&format!("hc{i}"));
    }
    let bits = log - 1;
    let mut inverse = |g: &mut G, name: &str| {
        g.inv(at);
        at += 4;
        g.name(name);
    };
    let mut fold = 0;
    if circle {
        for m in 0..n_pts {
            g.pick(&format!("hc{}", rev_inv(m, bits)));
            g.substr(4, 8);
            inverse(g, &format!("tw0_{}", 2 * m));
            g.data(&e4(0));
            g.pick(&format!("tw0_{}", 2 * m));
            g.f(OpFieldSub);
            g.name(&format!("tw0_{}", 2 * m + 1));
        }
        fold = 1;
    }
    for m in 0..n_pts {
        g.pick(&format!("hc{}", rev_inv(m, bits)));
        g.substr(0, 4);
        g.name(&format!("x{m}"));
    }
    let mut xs: Vec<String> = (0..n_pts).map(|m| format!("x{m}")).collect();
    let folds = if circle { step - 1 } else { step };
    for f in 0..folds {
        for (j, x) in xs.iter().enumerate() {
            g.pick(x);
            inverse(g, &format!("tw{}_{j}", fold + f as usize));
        }
        if f != folds - 1 {
            let next: Vec<String> = xs.iter().step_by(2).map(|x| format!("{x}d")).collect();
            for (x, nx) in xs.iter().step_by(2).zip(&next) {
                g.pick(x);
                g.op(OpDup, 0, Some(4));
                g.f(OpFieldMul);
                g.op(OpDup, 0, Some(4));
                g.f(OpFieldAdd);
                g.data(&e4(1));
                g.f(OpFieldSub);
                g.name(nx);
            }
            for x in &xs {
                g.drop_slot(x);
            }
            xs = next;
        }
    }
    for x in &xs {
        g.drop_slot(x);
    }
    for i in 0..n_pts {
        g.drop_slot(&format!("hc{i}"));
    }
}

fn rev_inv(m: usize, bits: u32) -> usize {
    if bits == 0 { 0 } else { m.reverse_bits() >> (usize::BITS - bits) }
}

fn drop_twiddles(g: &mut G) {
    let names: Vec<String> = g.st.iter().filter_map(|s| s.name.clone()).filter(|n| n.starts_with("tw")).collect();
    for n in names {
        g.drop_slot(&n);
    }
}

fn emit_ir(g: &mut G, ir: &[Value], oods_offset: &HashMap<(&str, usize), usize>, claimed_off: usize, mut hints: usize) {
    let mut last_use: HashMap<u64, usize> = HashMap::new();
    for (i, op) in ir.iter().enumerate() {
        for side in ["a", "b"] {
            if let Some(v) = op[side]["d"].as_u64() {
                last_use.insert(v, i);
            }
        }
    }
    let operand = |g: &mut G, r: &Value, i: usize, keep: bool| {
        if let Some(v) = r["d"].as_u64() {
            let name = format!("v{v}");
            if last_use[&v] == i && !keep { g.take(&name) } else { g.pick(&name) }
        } else if let Some(c) = r.get("c") {
            let c = qv(c);
            if c[1..] == [0; 3] {
                g.data(&e4(c[0]));
            } else if c[2..] == [0; 2] {
                g.data(&ept([c[0], c[1]]));
            } else {
                g.data(&eq_(c));
            }
        } else {
            let name = r["i"].as_str().unwrap();
            let k = r["k"].as_u64().unwrap() as usize;
            match name {
                "pre" | "trace" | "int" | "intp" | "comp" => g.read(oods_offset[&(name, k)], 16),
                "cs" => g.read(claimed_off + 16 * k, 16),
                _ => g.pick(name),
            }
        }
    };
    let mut max_live = 0;
    for (i, op) in ir.iter().enumerate() {
        match op["op"].as_str().unwrap() {
            "hint" => {
                let o = &op["o"];
                let product = ir[i..]
                    .iter()
                    .find_map(|m| (m["op"] == "mul" && (m["a"]["d"] == *o || m["b"]["d"] == *o)).then(|| m["o"].clone()))
                    .expect("hint without its inverse constraint");
                let one = serde_json::json!({"c": [1, 0, 0, 0]});
                assert!(
                    ir.iter().any(|e| e["op"] == "eq"
                        && ((e["a"]["d"] == product && e["b"] == one) || (e["b"]["d"] == product && e["a"] == one))),
                    "hint {o} is not an inverse"
                );
                g.read(hints, 16);
                hints += 16;
                g.name(&format!("v{o}"));
            }
            "eq" => {
                let same = op["a"]["d"].is_u64() && op["a"]["d"] == op["b"]["d"];
                operand(g, &op["a"], i, same);
                g.widen();
                operand(g, &op["b"], i, false);
                g.widen();
                g.check("composition gate equality");
            }
            kind => {
                let same = op["a"]["d"].is_u64() && op["a"]["d"] == op["b"]["d"];
                operand(g, &op["a"], i, same);
                operand(g, &op["b"], i, false);
                match kind {
                    "add" => g.f(OpFieldAdd),
                    "sub" => g.f(OpFieldSub),
                    "mul" => g.f(OpFieldMul),
                    "pmul" => pointwise_mul(g),
                    other => panic!("unknown gate {other}"),
                }
                g.name(&format!("v{}", op["o"]));
            }
        }
        max_live = max_live.max(g.st.len());
    }
    let dead: Vec<String> = g.st.iter().filter_map(|s| s.name.clone()).filter(|n| n.starts_with('v')).collect();
    for n in dead {
        g.drop_slot(&n);
    }
    eprintln!("composition IR: {} ops, peak stack {max_live}", ir.len());
}

fn pointwise_mul(g: &mut G) {
    g.widen();
    g.name("pb");
    g.widen();
    g.name("pa");
    for c in 0..4 {
        g.pick("pa");
        g.substr(4 * c, 4 * c + 4);
        g.pick("pb");
        g.substr(4 * c, 4 * c + 4);
        g.f(OpFieldMul);
        if c > 0 {
            g.cat();
        }
    }
    g.drop_slot("pa");
    g.drop_slot("pb");
}

fn define_m31_tower(g: &mut G) {
    g.data(&e4(P));
    g.data(&[&[2u8][..], &e4(P - 1), &e4(0), &[2], &e4(2), &e4(1), &e4(0), &e4(0)].concat());
    g.op(OpFieldDefine, 2, None);
}

fn spk_bytes(spk: &ScriptPublicKey) -> Vec<u8> {
    spk.version().to_be_bytes().into_iter().chain(spk.script().iter().copied()).collect()
}

fn successor(g: &mut G, spk: &[u8]) {
    g.op(OpTxInputIndex, 0, Some(0));
    g.op(OpAuthOutputCount, 1, Some(0));
    g.num(1);
    g.check_num("one successor");
    g.op(OpTxInputIndex, 0, Some(0));
    g.num(0);
    g.op(OpAuthOutputIdx, 2, Some(0));
    g.op(OpTxOutputSpk, 1, Some(spk.len()));
    g.data(spk);
    g.check("successor script");
    assert!(g.st.is_empty(), "successor check must end on an empty stack");
    g.num(1);
}

fn drop_all(g: &mut G) {
    assert!(g.st.iter().all(|s| s.name.is_some()), "unnamed leftovers on the stack: {:?}", g.st);
    while g.st.len() >= 2 {
        g.op(Op2Drop, 2, None);
    }
    if !g.st.is_empty() {
        g.op(OpDrop, 1, None);
    }
}

fn join_redeem(accepted_spk: &[u8], n: usize) -> Vec<u8> {
    let mut g = G::new(false, &[]);
    g.op(OpTxInputCount, 0, Some(0));
    g.num(n as i64);
    g.op(OpNumEqualVerify, 2, None);
    g.op(OpTxInputIndex, 0, Some(0));
    g.op(OpInputCovenantId, 1, Some(32));
    g.op(OpCovInputCount, 1, Some(0));
    g.num(n as i64);
    g.op(OpNumEqualVerify, 2, None);
    g.op(OpTxOutputCount, 0, Some(0));
    g.num(1);
    g.op(OpNumEqualVerify, 2, None);
    g.num(0);
    g.op(OpTxOutputSpk, 1, Some(accepted_spk.len()));
    g.data(accepted_spk);
    g.op(OpEqualVerify, 2, None);
    g.num(0);
    g.op(OpOutputCovenantId, 1, Some(32));
    g.op(OpTxInputIndex, 0, Some(0));
    g.op(OpInputCovenantId, 1, Some(32));
    g.op(OpEqual, 2, Some(0));
    g.s
}

fn accepted_redeem(root: &[u8], output: &[u8]) -> Vec<u8> {
    let mut g = G::new(false, &[]);
    g.data(root);
    g.data(output);
    g.op(Op2Drop, 2, None);
    g.op(OpTxInputIndex, 0, Some(0));
    g.op(OpAuthOutputCount, 1, Some(0));
    g.num(1);
    g.op(OpNumEqualVerify, 2, None);
    g.op(OpTxInputIndex, 0, Some(0));
    g.num(0);
    g.op(OpAuthOutputIdx, 2, Some(0));
    g.op(OpTxOutputSpk, 1, Some(0));
    g.op(OpTxInputIndex, 0, Some(0));
    g.op(OpTxInputSpk, 1, Some(0));
    g.op(OpEqual, 2, Some(0));
    g.s
}

pub fn spend(outpoint: TransactionOutpoint, redeem: &[u8]) -> TransactionInput {
    let mut sig = vec![];
    G::raw_data(&mut sig, redeem);
    TransactionInput::new_with_compute_budget(outpoint, sig, u64::MAX, 0)
}

pub fn bound(value: u64, redeem: &[u8], covenant_id: Hash) -> TransactionOutput {
    TransactionOutput {
        value,
        script_public_key: pay_to_script_hash_script(redeem),
        covenant: Some(CovenantBinding::new(0, covenant_id)),
    }
}

pub fn new_tx(inputs: Vec<TransactionInput>, outputs: Vec<TransactionOutput>, payload: Vec<u8>) -> Transaction {
    Transaction::new(1, inputs, outputs, 0, SUBNETWORK_ID_NATIVE, 0, payload)
}

pub fn start_tx(redeems: &[&[u8]], funding: TransactionOutpoint) -> Transaction {
    let outputs = redeems.iter().map(|r| TransactionOutput::new(VALUE, pay_to_script_hash_script(r))).collect();
    let mut tx = new_tx(vec![spend(funding, &[OpTrue])], outputs, vec![]);
    tx.populate_genesis_covenants(&[GenesisCovenantGroup::new(0, (0..redeems.len() as u32).collect())]).unwrap();
    tx.finalize();
    tx
}

pub fn part_tx(start: &Transaction, k: usize, redeem: &[u8], payload: &[u8], successors: &[&[u8]]) -> Transaction {
    let x = start.outputs[k].covenant.unwrap().covenant_id;
    let value = (VALUE - FEE) / successors.len() as u64;
    let outputs = successors.iter().map(|s| bound(value, s, x)).collect();
    new_tx(vec![spend(TransactionOutpoint::new(start.id(), k as u32), redeem)], outputs, payload.to_vec())
}

#[derive(Debug)]
pub struct Mass {
    bytes: u64,
    compute: u64,
    transient: u64,
    storage: u64,
}

#[derive(Clone, Default)]
pub struct Ledger {
    pub utxos: HashMap<TransactionOutpoint, UtxoEntry>,
}

impl Ledger {
    fn fund(&mut self, seed: u8, value: u64) -> TransactionOutpoint {
        let outpoint = TransactionOutpoint::new(TransactionId::from_bytes([seed; 32]), 0);
        self.utxos.insert(outpoint, UtxoEntry::new(value, pay_to_script_hash_script(&[OpTrue]), 0, false, None));
        outpoint
    }

    fn start(&mut self, p: &Parts, seed: u8) -> (Transaction, Mass) {
        let funding = self.fund(seed, p.n_parts() as u64 * VALUE + FEE);
        let redeems: Vec<&[u8]> = (0..p.n_parts()).map(|k| p.part(k).redeem.as_slice()).collect();
        self.accept(start_tx(&redeems, funding), &[]).expect("start")
    }

    pub fn accept(&mut self, mut tx: Transaction, checks: &[String]) -> Result<(Transaction, Mass), String> {
        let entries = tx
            .inputs
            .iter()
            .map(|i| self.utxos.get(&i.previous_outpoint).cloned().ok_or_else(|| "spends a missing output".to_string()))
            .collect::<Result<Vec<_>, _>>()?;
        if tx.outputs.iter().map(|o| o.value).sum::<u64>() > entries.iter().map(|e| e.amount).sum::<u64>() {
            return Err("outputs exceed inputs".to_string());
        }
        let populated = MutableTransaction::with_entries(tx.clone(), entries.clone());
        let verifiable = populated.as_verifiable();
        let covenants = CovenantsContext::from_tx(&verifiable).map_err(|e| format!("{e:?}"))?;
        let cache = Cache::new(10_000);
        let reused = SigHashReusedValuesUnsync::new();
        let mut units = vec![];
        for (i, (input, entry)) in tx.inputs.iter().zip(&entries).enumerate() {
            let ctx = EngineCtx::new(&cache).with_reused(&reused).with_covenants_ctx(&covenants).with_pq_opcodes(true);
            let mut vm = TxScriptEngine::from_transaction_input_with_script_units_limit(
                &verifiable,
                input,
                i,
                entry,
                ctx,
                Default::default(),
                ScriptUnits(u64::MAX),
            );
            vm.execute().map_err(|e| format!("input {i}: {}", explain(checks, &e)))?;
            units.push(vm.used_script_units());
        }
        for (input, units) in tx.inputs.iter_mut().zip(units) {
            let budget = ComputeBudget::checked_covering_script_units(units).ok_or("compute budget exceeds u16")?;
            input.compute_commit = ComputeCommit::ComputeBudget(budget);
        }
        tx.finalize();

        let calc = MassCalculator::new_with_consensus_params(&MAINNET_PARAMS);
        let masses = calc.calc_non_contextual_masses(&tx);
        let storage = calc
            .calc_contextual_masses(&MutableTransaction::with_entries(tx.clone(), entries).as_verifiable())
            .ok_or("storage mass overflow")?
            .storage_mass;
        let limits = MAINNET_PARAMS.block_mass_limits;
        let sig_limit = MAINNET_PARAMS.max_signature_script_len;
        if let Some(sig) = tx.inputs.iter().map(|i| i.signature_script.len()).find(|&n| n > sig_limit) {
            return Err(format!("signature script {sig} exceeds {sig_limit}"));
        }
        for (what, mass, limit) in [
            ("compute", masses.compute_mass, limits.compute),
            ("transient", masses.transient_mass, limits.transient),
            ("storage", storage, limits.storage),
        ] {
            if mass > limit {
                return Err(format!("{what} mass {mass} exceeds the block limit {limit}"));
            }
        }

        for input in &tx.inputs {
            self.utxos.remove(&input.previous_outpoint);
        }
        for (i, out) in tx.outputs.iter().enumerate() {
            let entry = UtxoEntry::new(out.value, out.script_public_key.clone(), 0, false, out.covenant.map(|c| c.covenant_id));
            self.utxos.insert(TransactionOutpoint::new(tx.id(), i as u32), entry);
        }
        let bytes = transaction_estimated_serialized_size(&tx);
        Ok((tx, Mass { bytes, compute: masses.compute_mass, transient: masses.transient_mass, storage }))
    }
}

fn explain(checks: &[String], e: &TxScriptError) -> String {
    match e {
        TxScriptError::OutOfBoundsSubstring(start, _, _) if *start as i64 >= FAIL_BASE => {
            let id = ((*start as i64 - FAIL_BASE) / 2) as usize;
            format!("debug check #{id} failed: {}", checks[id])
        }
        other => format!("{other:?}"),
    }
}

pub fn load_proof() -> Proof {
    let json = match std::env::var("STWO_PROOF_JSON").ok().filter(|p| !p.is_empty()) {
        Some(path) => std::fs::read_to_string(path).unwrap(),
        None => include_str!("../test-data/stwo/recursion_proof_b1_q70.json").to_string(),
    };
    Proof { j: serde_json::from_str(&json).unwrap() }
}

#[test]
fn stwo_cairo_proof_verifies_across_parallel_transactions() {
    let pf = load_proof();

    let dbg = build(&pf, true);
    let mut l = Ledger::default();
    let (start, _) = l.start(&dbg, 1);
    for (what, expected_check) in [
        ("interaction pow nonce", "proof of work"),
        ("claimed sum", "logup sum"),
        ("trace value at OODS", "composition gate equality"),
        ("last layer", "proof of work"),
        ("context", "context digest"),
        ("trace leaf", "trace tree 1 root"),
        ("trace path", "trace tree 2 root"),
        ("interaction leaf", "trace tree 2 root"),
        ("FRI witness", "FRI layer 1 root"),
        ("FRI path", "FRI layer 0 root"),
        ("composition leaf", "trace tree 3 root"),
        ("DEEP inverse", "claimed inverse"),
    ] {
        let (k, at) = dbg.at[what];
        let mut payload = dbg.part(k).payload.clone();
        payload[at] ^= 1;
        let tx = part_tx(&start, k, &dbg.part(k).redeem, &payload, &[&dbg.join]);
        let err = l.clone().accept(tx, &dbg.part(k).checks).unwrap_err();
        assert!(err.ends_with(expected_check), "tampered {what}: expected `{expected_check}` to fail, got {err}");
    }
    let mut wrong_digest = dbg.setup.redeem.clone();
    let at = wrong_digest.windows(32).position(|w| w == dbg.digest).unwrap();
    wrong_digest[at] ^= 1;
    let mut redeems: Vec<&[u8]> = (0..dbg.n_parts()).map(|k| dbg.part(k).redeem.as_slice()).collect();
    redeems[0] = &wrong_digest;
    let funding = l.fund(2, dbg.n_parts() as u64 * VALUE + FEE);
    let (other, _) = l.accept(start_tx(&redeems, funding), &[]).unwrap();
    let err = l.clone().accept(part_tx(&other, 0, &wrong_digest, &dbg.setup.payload, &[&dbg.join]), &dbg.setup.checks).unwrap_err();
    assert!(err.ends_with("context digest"), "setup bound to another context digest: {err}");
    for k in 0..dbg.n_parts() {
        let tx = part_tx(&start, k, &dbg.part(k).redeem, &dbg.part(k).payload, &[&dbg.join]);
        l.accept(tx, &dbg.part(k).checks).unwrap_or_else(|e| panic!("debug part {k}: {e}"));
    }

    let b = build(&pf, false);
    let n = b.n_parts();
    let mut l = Ledger::default();
    let mut report: Vec<(String, Mass)> = vec![];
    let (start, mass) = l.start(&b, 1);
    report.push(("start".to_string(), mass));
    let x = start.outputs[0].covenant.unwrap().covenant_id;
    let q1 = b.part(1);
    let tx = part_tx(&start, 1, &q1.redeem, &q1.payload, &[&b.accepted]);
    assert!(l.clone().accept(tx, &[]).is_err(), "a verifier must pay only to the join script");
    let tx = part_tx(&start, 1, &q1.redeem, &q1.payload, &[&b.join, &b.join]);
    assert!(l.clone().accept(tx, &[]).is_err(), "a verifier must have exactly one successor");

    let receipt = |inputs: usize| bound(inputs as u64 * (VALUE - FEE) - FEE, &b.accepted, x);
    let mut joins = vec![];
    for k in 0..n {
        if k == n - 1 {
            let mut inputs = joins.clone();
            inputs.push(spend(TransactionOutpoint::new(start.id(), k as u32), &b.part(k).redeem));
            assert!(l.clone().accept(new_tx(inputs, vec![receipt(n)], vec![]), &[]).is_err(), "join must not take an unverified part");
        }
        let tx = part_tx(&start, k, &b.part(k).redeem, &b.part(k).payload, &[&b.join]);
        let (tx, mass) = l.accept(tx, &[]).unwrap_or_else(|e| panic!("part {k}: {e}"));
        assert!(tx.inputs.iter().all(|i| i.previous_outpoint.transaction_id == start.id()), "parts must spend only the start");
        let name = match k {
            0 => "setup".to_string(),
            _ => format!("queries {}-{}", b.batches[k - 1].start, b.batches[k - 1].end - 1),
        };
        report.push((name, mass));
        joins.push(spend(TransactionOutpoint::new(tx.id(), 0), &b.join));
    }

    assert!(l.clone().accept(new_tx(joins[1..].to_vec(), vec![receipt(n - 1)], vec![]), &[]).is_err(), "join must see every part");
    let (other, _) = l.start(&b, 2);
    let (foreign, _) = l.accept(part_tx(&other, 1, &q1.redeem, &q1.payload, &[&b.join]), &[]).unwrap();
    let mut mixed = joins.clone();
    mixed[1] = spend(TransactionOutpoint::new(foreign.id(), 0), &b.join);
    assert!(l.clone().accept(new_tx(mixed, vec![receipt(n)], vec![]), &[]).is_err(), "join must reject a part of another run");

    let (join, mass) = l.accept(new_tx(joins, vec![receipt(n)], vec![]), &[]).expect("join");
    report.push(("join".to_string(), mass));
    assert_eq!(join.outputs[0].covenant.unwrap().covenant_id, x);
    assert_eq!(join.outputs[0].script_public_key, pay_to_script_hash_script(&b.accepted));
    let held = spend(TransactionOutpoint::new(join.id(), 0), &b.accepted);
    let value = join.outputs[0].value - FEE;
    let moved = new_tx(vec![held.clone()], vec![bound(value, &b.join, x)], vec![]);
    assert!(l.clone().accept(moved, &[]).is_err(), "the receipt must keep its script");
    l.accept(new_tx(vec![held], vec![bound(value, &b.accepted, x)], vec![]), &[]).expect("receipt carried forward");

    let limits = MAINNET_PARAMS.block_mass_limits;
    println!(
        "blowup 2^{}, {} queries, {} pow bits, {WIDTH} queries per transaction",
        pf.c("log_blowup"),
        pf.c("n_queries"),
        pf.c("pow_bits")
    );
    for (name, m) in &report {
        println!("{name}: {} bytes, compute mass {}, transient mass {}, storage mass {}", m.bytes, m.compute, m.transient, m.storage);
    }
    let total = |f: fn(&Mass) -> u64| report.iter().map(|(_, m)| f(m)).sum::<u64>();
    let transient = total(|m| m.transient);
    println!(
        "total: {} transactions, {} bytes, compute mass {}, transient mass {}",
        report.len(),
        total(|m| m.bytes),
        total(|m| m.compute),
        transient
    );
    println!("dependency levels: start, then {n} parallel transactions, then join");
    let largest = report[1..=n].iter().map(|(_, m)| m.transient).max().unwrap();
    println!("largest parallel transaction: {:.1}% of the block transient limit", 100.0 * largest as f64 / limits.transient as f64);
    println!("block space: at least {} blocks by transient mass", transient.div_ceil(limits.transient));
    println!("setup script: {} bytes", b.setup.redeem.len());
    let mut prev = 0;
    for (name, end) in &b.sections {
        println!("{name}: {} bytes", end - prev);
        prev = *end;
    }
    println!("query script: {} bytes for {WIDTH} queries", b.queries[0].redeem.len());
    println!("join script: {} bytes, receipt script: {} bytes", b.join.len(), b.accepted.len());
}
