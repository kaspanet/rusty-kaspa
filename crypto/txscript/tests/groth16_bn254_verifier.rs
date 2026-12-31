//! VM-only Groth16 fixture. This transaction exceeds both mainnet block mass limits
//! (compute and transient), so it cannot be included in a block.

#![allow(clippy::arithmetic_side_effects)]

use ark_bn254::{Bn254, Config as BnParams, Fq, Fq2, Fq6, Fq12, Fr, G1Affine, G2Affine};
use ark_ec::{
    AffineRepr, CurveGroup,
    bn::{BnConfig, G2Prepared},
    pairing::Pairing,
    short_weierstrass::SWCurveConfig,
};
use ark_ff::{BigInteger, Field, One, PrimeField, Zero};
use ark_groth16::{Groth16, Proof, VerifyingKey, prepare_verifying_key};
use ark_serialize::CanonicalDeserialize;
use kaspa_consensus_core::{
    config::params::MAINNET_PARAMS,
    hashing::sighash::SigHashReusedValuesUnsync,
    mass::{MassCalculator, ScriptUnits, transaction_estimated_serialized_size},
    subnets::SUBNETWORK_ID_NATIVE,
    tx::{MutableTransaction, Transaction, TransactionId, TransactionInput, TransactionOutpoint, TransactionOutput, UtxoEntry},
};
use kaspa_txscript::{EngineCtx, TxScriptEngine, caches::Cache, opcodes::codes::*, pay_to_script_hash_script};
use kaspa_txscript_errors::TxScriptError;

const VK: &str = "e2f26dbea299f5223b646cb1fb33eadb059d9407559d7441dfd902e3a79a4d2dabb73dc17fbc13021e2471e0c08bd67d8401f52b73d6d07483794cad4778180e0c06f33bbc4c79a9cadef253a68084d382f17788f885c9afd176f7cb2f036789edf692d95cbdde46ddda5ef7d422436779445c5e66006a42761e1f12efde0018c212f3aeb785e49712e7a9353349aaf1255dfb31b7bf60723a480d9293938e1933033e7fea1f40604eaacf699d4be9aacc577054a0db22d9129a1728ff85a01a1c3af829b62bf4914c0bcf2c81a4bd577190eff5f194ee9bac95faefd53cb0030600000000000000e43bdc655d0f9d730535554d9caa611ddd152c081a06a932a8e1d5dc259aac123f42a188f683d869873ccc4c119442e57b056e03e2fa92f2028c97bc20b9078747c30f85444697fdf436e348711c011115963f855197243e4b39e6cbe236ca8ba7f2042e11f9255afbb6c6e2c3accb88e401f2aac21c097c92b3fbdb99f98a9b0dcd6c075ada6ed0ddfece1d4a2d005f61a7d5df0b75c18a5b2374d64e495fab93d4c4b1200394d5253cce2f25a59b862ee8e4cd43686603faa09d5d0d3c1c8f";
const PROOF: &str = "570253c0c483a1b16460118e63c155f3684e784ae7d97e8fc3f544128b37fe15075eab5ac31150c8a44253d8525971241bbd7227fcefbae2db4ae71675c56a2e0eb9235136b15ab72f16e707832f3d6ae5b0ba7cca53ae17cb52b3201919eb9d908c16297abd90aa7e00267bc21a9a78116e717d4d76edd44e21cca17e3d592d";
const INPUTS: [&str; 5] = [
    "a54dc85ac99f851c92d7c96d7318af4100000000000000000000000000000000",
    "dbe7c0194edfcc37eb4d422a998c1f5600000000000000000000000000000000",
    "a95ac0b37bfedcd8136e6c1143086bf500000000000000000000000000000000",
    "d223ffcb21c6ffcb7c8f60392ca49dde00000000000000000000000000000000",
    "c07a65145c3cb48b6101962ea607a4dd93c753bb26975cb47feb00d3666e4404",
];
const FAIL_BASE: i64 = 1_000_000_000;

fn unhex(s: &str) -> Vec<u8> {
    kaspa_txscript::hex::decode(s).unwrap()
}

fn fq(x: &Fq) -> Vec<u8> {
    let mut b = x.into_bigint().to_bytes_le();
    b.resize(32, 0);
    b
}
fn fq2(x: &Fq2) -> Vec<u8> {
    [fq(&x.c0), fq(&x.c1)].concat()
}
fn fq6(x: &Fq6) -> Vec<u8> {
    [fq2(&x.c0), fq2(&x.c1), fq2(&x.c2)].concat()
}
fn fq12(x: &Fq12) -> Vec<u8> {
    [fq6(&x.c0), fq6(&x.c1)].concat()
}
fn decode(b: &[u8]) -> Fq12 {
    let mut b = b.to_vec();
    b.resize(384, 0);
    let e: Vec<Fq> = b.chunks(32).map(Fq::from_le_bytes_mod_order).collect();
    let f2 = |i: usize| Fq2::new(e[i], e[i + 1]);
    Fq12::new(Fq6::new(f2(0), f2(2), f2(4)), Fq6::new(f2(6), f2(8), f2(10)))
}

type V = usize;

enum Ins {
    Const(Vec<u8>),
    Read(usize, usize),
    Op(u8, V, V),
    Substr(V, usize, usize),
    Cat(V, V),
    Bit(V, usize),
    Check(V, V, String),
    Checkpoint(V, String),
}

impl Ins {
    fn operands(&self, debug: bool) -> Vec<V> {
        match self {
            Ins::Const(_) | Ins::Read(..) => vec![],
            Ins::Op(_, a, b) | Ins::Cat(a, b) | Ins::Check(a, b, _) => vec![*a, *b],
            Ins::Substr(a, ..) | Ins::Bit(a, _) => vec![*a],
            Ins::Checkpoint(a, _) => {
                if debug {
                    vec![*a]
                } else {
                    vec![]
                }
            }
        }
    }
    fn has_result(&self) -> bool {
        !matches!(self, Ins::Check(..) | Ins::Checkpoint(..))
    }
}

struct Prog {
    ins: Vec<Ins>,
    val: Vec<Vec<u8>>,
    payload: Vec<u8>,
}

impl Prog {
    fn emit(&mut self, ins: Ins, val: Vec<u8>) -> V {
        self.ins.push(ins);
        self.val.push(val);
        self.ins.len() - 1
    }
    fn c(&mut self, bytes: Vec<u8>) -> V {
        self.emit(Ins::Const(bytes.clone()), bytes)
    }
    fn read(&mut self, at: usize, len: usize) -> V {
        let v = self.payload[at..at + len].to_vec();
        self.emit(Ins::Read(at, len), v)
    }
    fn op(&mut self, code: u8, a: V, b: V) -> V {
        let (x, y) = (decode(&self.val[a]), decode(&self.val[b]));
        let r = if code == OpFieldAdd {
            x + y
        } else if code == OpFieldSub {
            x - y
        } else {
            x * y
        };
        let w = self.val[a].len().max(self.val[b].len());
        self.emit(Ins::Op(code, a, b), fq12(&r)[..w].to_vec())
    }
    fn add(&mut self, a: V, b: V) -> V {
        self.op(OpFieldAdd, a, b)
    }
    fn sub(&mut self, a: V, b: V) -> V {
        self.op(OpFieldSub, a, b)
    }
    fn mul(&mut self, a: V, b: V) -> V {
        self.op(OpFieldMul, a, b)
    }
    fn sq(&mut self, a: V) -> V {
        self.mul(a, a)
    }
    fn dbl(&mut self, a: V) -> V {
        self.add(a, a)
    }
    fn inv(&mut self, a: V) -> V {
        let w = self.val[a].len();
        let at = self.payload.len();
        self.payload.extend_from_slice(&fq12(&decode(&self.val[a]).inverse().expect("inverse of zero"))[..w]);
        let h = self.read(at, w);
        let product = self.mul(a, h);
        let one = self.c(fq12(&Fq12::one())[..w].to_vec());
        self.check(product, one, "claimed inverse");
        h
    }
    fn neg(&mut self, a: V) -> V {
        let zero = self.c(fq(&Fq::zero()));
        self.sub(zero, a)
    }
    fn substr(&mut self, a: V, from: usize, to: usize) -> V {
        let v = self.val[a][from..to].to_vec();
        self.emit(Ins::Substr(a, from, to), v)
    }
    fn cat(&mut self, a: V, b: V) -> V {
        let v = [self.val[a].clone(), self.val[b].clone()].concat();
        self.emit(Ins::Cat(a, b), v)
    }
    fn bit(&mut self, s: V, i: usize) -> V {
        let b = (self.val[s][i / 8] >> (i % 8)) & 1;
        self.emit(Ins::Bit(s, i), fq(&Fq::from(b)))
    }
    fn check(&mut self, a: V, b: V, label: &str) {
        assert_eq!(decode(&self.val[a]), decode(&self.val[b]), "native check failed: {label}");
        self.emit(Ins::Check(a, b, label.to_string()), vec![]);
    }
    fn checkpoint(&mut self, a: V, label: &str) {
        self.emit(Ins::Checkpoint(a, label.to_string()), vec![]);
    }
    fn widen2(&mut self, a: V) -> V {
        if self.val[a].len() == 64 {
            return a;
        }
        let zero = self.c(vec![0; 64]);
        self.add(a, zero)
    }
}

fn push_data(s: &mut Vec<u8>, d: &[u8]) {
    match d.len() {
        0 => s.push(OpFalse),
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

fn push_num(s: &mut Vec<u8>, n: i64) {
    match n {
        0 => s.push(OpFalse),
        1..=16 => s.push(0x50 + n as u8),
        _ => {
            let mut b: Vec<u8> = n.to_le_bytes().into_iter().rev().skip_while(|&x| x == 0).collect();
            b.reverse();
            if b.last().unwrap() & 0x80 != 0 {
                b.push(0);
            }
            push_data(s, &b);
        }
    }
}

fn field_definition() -> (Vec<u8>, Vec<u8>) {
    use ark_ff::{Fp2Config, Fp6Config, Fp12Config};
    let levels = [
        vec![2],
        fq(&ark_bn254::Fq2Config::NONRESIDUE),
        vec![0; 32],
        vec![3],
        fq2(&ark_bn254::Fq6Config::NONRESIDUE),
        vec![0; 128],
        vec![2],
        fq6(&ark_bn254::Fq12Config::NONRESIDUE),
        vec![0; 192],
    ]
    .concat();
    (Fq::MODULUS.to_bytes_le(), levels)
}

fn compile(p: &Prog, debug: bool) -> (Vec<u8>, Vec<String>, usize) {
    let mut last = vec![None; p.ins.len()];
    for (i, ins) in p.ins.iter().enumerate() {
        for v in ins.operands(debug) {
            last[v] = Some(i);
        }
    }
    let (fp, levels) = field_definition();
    let mut s = vec![];
    push_data(&mut s, &fp);
    push_data(&mut s, &levels);
    s.push(OpFieldDefine);
    let mut labels = vec![];
    let mut st: Vec<V> = vec![];
    let mut peak = 0;
    const TEMP: V = usize::MAX;
    for (i, ins) in p.ins.iter().enumerate() {
        if matches!(ins, Ins::Checkpoint(..)) && !debug {
            continue;
        }
        let ops = ins.operands(debug);
        for (j, &v) in ops.iter().enumerate() {
            let pos = st.iter().rposition(|&x| x == v).unwrap();
            let depth = st.len() - 1 - pos;
            if last[v] == Some(i) && !ops[j + 1..].contains(&v) {
                match depth {
                    0 => {}
                    1 => s.push(OpSwap),
                    2 => s.push(OpRot),
                    d => {
                        push_num(&mut s, d as i64);
                        s.push(OpRoll);
                    }
                }
                st.remove(pos);
            } else {
                match depth {
                    0 => s.push(OpDup),
                    1 => s.push(OpOver),
                    d => {
                        push_num(&mut s, d as i64);
                        s.push(OpPick);
                    }
                }
            }
            st.push(TEMP);
        }
        let mut fail = |s: &mut Vec<u8>, label: &str| {
            let id = labels.len() as i64;
            labels.push(label.to_string());
            s.extend([OpEqual, OpNotIf]);
            push_num(s, FAIL_BASE + 2 * id);
            push_num(s, FAIL_BASE + 2 * id + 1);
            s.extend([OpTxPayloadSubstr, OpEndIf]);
        };
        match ins {
            Ins::Const(b) => push_data(&mut s, b),
            Ins::Read(at, len) => {
                push_num(&mut s, *at as i64);
                push_num(&mut s, (at + len) as i64);
                s.push(OpTxPayloadSubstr);
            }
            Ins::Op(code, ..) => s.push(*code),
            Ins::Substr(_, from, to) => {
                push_num(&mut s, *from as i64);
                push_num(&mut s, *to as i64);
                s.push(OpSubstr);
            }
            Ins::Cat(..) => s.push(OpCat),
            Ins::Bit(_, i) => {
                push_num(&mut s, (i / 8) as i64);
                push_num(&mut s, (i / 8 + 1) as i64);
                s.push(OpSubstr);
                push_data(&mut s, &[0]);
                s.push(OpCat);
                push_num(&mut s, 1 << (i % 8));
                s.push(OpDiv);
                push_num(&mut s, 2);
                s.push(OpMod);
                push_num(&mut s, 1);
                s.push(OpNum2Bin);
                push_data(&mut s, &[0; 31]);
                s.push(OpCat);
            }
            Ins::Check(_, _, label) => {
                if debug {
                    fail(&mut s, label)
                } else {
                    s.push(OpEqualVerify)
                }
            }
            Ins::Checkpoint(v, label) => {
                push_data(&mut s, &p.val[*v]);
                fail(&mut s, label);
            }
        }
        st.truncate(st.len() - ops.len());
        if ins.has_result() {
            match last[i] {
                Some(_) => st.push(i),
                None => s.push(OpDrop),
            }
        }
        peak = peak.max(st.len());
    }
    assert!(st.is_empty(), "values left on the stack: {st:?}");
    s.push(OpTrue);
    (s, labels, peak)
}

fn on_curve(p: &mut Prog, x: V, y: V, b: V, label: &str) {
    let y2 = p.sq(y);
    let x2 = p.sq(x);
    let x3 = p.mul(x2, x);
    let rhs = p.add(x3, b);
    p.check(y2, rhs, label);
}

type Point = [V; 3];

fn g1_double(p: &mut Prog, [x, y, z]: Point, b3: V) -> Point {
    let t0 = p.mul(y, y);
    let z3 = p.dbl(t0);
    let z3 = p.dbl(z3);
    let z3 = p.dbl(z3);
    let t1 = p.mul(y, z);
    let t2 = p.mul(z, z);
    let t2 = p.mul(b3, t2);
    let x3 = p.mul(t2, z3);
    let y3 = p.add(t0, t2);
    let z3 = p.mul(t1, z3);
    let t1 = p.dbl(t2);
    let t2 = p.add(t1, t2);
    let t0 = p.sub(t0, t2);
    let y3 = p.mul(t0, y3);
    let y3 = p.add(x3, y3);
    let t1 = p.mul(x, y);
    let x3 = p.mul(t0, t1);
    let x3 = p.dbl(x3);
    [x3, y3, z3]
}

fn g1_add(p: &mut Prog, [x1, y1, z1]: Point, [x2, y2, z2]: Point, b3: V) -> Point {
    let t0 = p.mul(x1, x2);
    let t1 = p.mul(y1, y2);
    let t2 = p.mul(z1, z2);
    let t3 = p.add(x1, y1);
    let t4 = p.add(x2, y2);
    let t3 = p.mul(t3, t4);
    let t4 = p.add(t0, t1);
    let t3 = p.sub(t3, t4);
    let t4 = p.add(y1, z1);
    let x3 = p.add(y2, z2);
    let t4 = p.mul(t4, x3);
    let x3 = p.add(t1, t2);
    let t4 = p.sub(t4, x3);
    let x3 = p.add(x1, z1);
    let y3 = p.add(x2, z2);
    let x3 = p.mul(x3, y3);
    let y3 = p.add(t0, t2);
    let y3 = p.sub(x3, y3);
    let x3 = p.dbl(t0);
    let t0 = p.add(x3, t0);
    let t2 = p.mul(b3, t2);
    let z3 = p.add(t1, t2);
    let t1 = p.sub(t1, t2);
    let y3 = p.mul(b3, y3);
    let x3 = p.mul(t4, y3);
    let t2 = p.mul(t3, t1);
    let x3 = p.sub(t2, x3);
    let y3 = p.mul(y3, t0);
    let t1 = p.mul(t1, z3);
    let y3 = p.add(t1, y3);
    let t0 = p.mul(t0, t3);
    let z3 = p.mul(z3, t4);
    let z3 = p.add(z3, t0);
    [x3, y3, z3]
}

fn public_input_point(p: &mut Prog, vk: &VerifyingKey<Bn254>, scalars: &[V]) -> (V, V) {
    let b3 = p.c(fq(&Fq::from(9u8)));
    let zero = p.c(fq(&Fq::zero()));
    let one = p.c(fq(&Fq::one()));
    let bases: Vec<Point> = vk.gamma_abc_g1[1..].iter().map(|g| [p.c(fq(&g.x)), p.c(fq(&g.y)), one]).collect();
    let mut acc = [zero, one, zero];
    for bit in (0..254).rev() {
        acc = g1_double(p, acc, b3);
        for (s, g) in scalars.iter().zip(&bases) {
            let sum = g1_add(p, acc, *g, b3);
            let b = p.bit(*s, bit);
            acc = std::array::from_fn(|k| {
                let d = p.sub(sum[k], acc[k]);
                let d = p.mul(b, d);
                p.add(acc[k], d)
            });
        }
    }
    let g0 = &vk.gamma_abc_g1[0];
    let g0 = [p.c(fq(&g0.x)), p.c(fq(&g0.y)), one];
    let [x, y, z] = g1_add(p, acc, g0, b3);
    let zi = p.inv(z);
    (p.mul(x, zi), p.mul(y, zi))
}

type Line = [V; 3];

fn double_step(p: &mut Prog, r: &mut Point, two_inv: V, coeff_b: V) -> Line {
    let [rx, ry, rz] = *r;
    let a = p.mul(rx, ry);
    let a = p.mul(a, two_inv);
    let b = p.sq(ry);
    let c = p.sq(rz);
    let c2 = p.dbl(c);
    let c3 = p.add(c2, c);
    let e = p.mul(coeff_b, c3);
    let e2 = p.dbl(e);
    let f = p.add(e2, e);
    let g = p.add(b, f);
    let g = p.mul(g, two_inv);
    let yz = p.add(ry, rz);
    let yz2 = p.sq(yz);
    let bc = p.add(b, c);
    let h = p.sub(yz2, bc);
    let i = p.sub(e, b);
    let j = p.sq(rx);
    let e_sq = p.sq(e);
    let bf = p.sub(b, f);
    let x = p.mul(a, bf);
    let g2 = p.sq(g);
    let e_sq2 = p.dbl(e_sq);
    let e_sq3 = p.add(e_sq2, e_sq);
    let y = p.sub(g2, e_sq3);
    let z = p.mul(b, h);
    *r = [x, y, z];
    let neg_h = p.neg(h);
    let j2 = p.dbl(j);
    let j3 = p.add(j2, j);
    [neg_h, j3, i]
}

fn add_step(p: &mut Prog, r: &mut Point, qx: V, qy: V) -> Line {
    let [rx, ry, rz] = *r;
    let t = p.mul(qy, rz);
    let theta = p.sub(ry, t);
    let t = p.mul(qx, rz);
    let lambda = p.sub(rx, t);
    let c = p.sq(theta);
    let d = p.sq(lambda);
    let e = p.mul(lambda, d);
    let f = p.mul(rz, c);
    let g = p.mul(rx, d);
    let ef = p.add(e, f);
    let g2 = p.dbl(g);
    let h = p.sub(ef, g2);
    let x = p.mul(lambda, h);
    let gh = p.sub(g, h);
    let t1 = p.mul(theta, gh);
    let t2 = p.mul(e, ry);
    let y = p.sub(t1, t2);
    let z = p.mul(rz, e);
    *r = [x, y, z];
    let t1 = p.mul(theta, qx);
    let t2 = p.mul(lambda, qy);
    let j = p.sub(t1, t2);
    let neg_theta = p.neg(theta);
    [lambda, neg_theta, j]
}

fn ell(p: &mut Prog, f: V, [c0, c1, c2]: Line, px: V, py: V) -> V {
    let c0 = p.mul(c0, py);
    let c0 = p.widen2(c0);
    let c1 = p.mul(c1, px);
    let c1 = p.widen2(c1);
    let c2 = p.widen2(c2);
    let mut l = c0;
    for part in [None, None, Some(c1), Some(c2), None] {
        let part = part.unwrap_or_else(|| p.c(vec![0; 64]));
        l = p.cat(l, part);
    }
    p.mul(f, l)
}

fn conj2(p: &mut Prog, a: V) -> V {
    let lo = p.substr(a, 0, 32);
    let hi = p.substr(a, 32, 64);
    let hi = p.neg(hi);
    p.cat(lo, hi)
}

fn cyclotomic_inverse(p: &mut Prog, f: V) -> V {
    let lo = p.substr(f, 0, 192);
    let hi = p.substr(f, 192, 384);
    let hi = p.neg(hi);
    p.cat(lo, hi)
}

fn frobenius(p: &mut Prog, f: V, power: usize) -> V {
    let mut out: Option<V> = None;
    for i in 0..6 {
        let mut unit = vec![0u8; 384];
        unit[64 * i..64 * i + 64].copy_from_slice(&fq2(&Fq2::one()));
        let image = fq12(&decode(&unit).frobenius_map(power));
        assert!(image.iter().enumerate().all(|(k, &b)| b == 0 || (64 * i..64 * i + 64).contains(&k)));
        let mut chunk = p.substr(f, 64 * i, 64 * i + 64);
        if power % 2 == 1 {
            chunk = conj2(p, chunk);
        }
        let k = &image[64 * i..64 * i + 64];
        if k != fq2(&Fq2::one()) {
            let k = p.c(k.to_vec());
            chunk = p.mul(chunk, k);
        }
        out = Some(match out {
            None => chunk,
            Some(acc) => p.cat(acc, chunk),
        });
    }
    out.unwrap()
}

fn exp_by_neg_x(p: &mut Prog, f: V) -> V {
    let x = BnParams::X[0];
    let mut r = f;
    for bit in (0..63 - x.leading_zeros()).rev() {
        r = p.sq(r);
        if (x >> bit) & 1 == 1 {
            r = p.mul(r, f);
        }
    }
    cyclotomic_inverse(p, r)
}

fn final_exponentiation(p: &mut Prog, f: V) -> V {
    let f1 = cyclotomic_inverse(p, f);
    let f2 = p.inv(f);
    let r = p.mul(f1, f2);
    let rf = frobenius(p, r, 2);
    let r = p.mul(rf, r);
    p.checkpoint(r, "final exponentiation, easy part");
    let y0 = exp_by_neg_x(p, r);
    let y1 = p.sq(y0);
    let y2 = p.sq(y1);
    let y3 = p.mul(y2, y1);
    let y4 = exp_by_neg_x(p, y3);
    let y5 = p.sq(y4);
    let y6 = exp_by_neg_x(p, y5);
    let y3 = cyclotomic_inverse(p, y3);
    let y6 = cyclotomic_inverse(p, y6);
    let y7 = p.mul(y6, y4);
    let y8 = p.mul(y7, y3);
    let y9 = p.mul(y8, y1);
    let y10 = p.mul(y8, y4);
    let y11 = p.mul(y10, r);
    let y12 = frobenius(p, y9, 1);
    let y13 = p.mul(y12, y11);
    let y8 = frobenius(p, y8, 2);
    let y14 = p.mul(y8, y13);
    let r = cyclotomic_inverse(p, r);
    let y15 = p.mul(r, y9);
    let y15 = frobenius(p, y15, 3);
    p.mul(y15, y14)
}

enum G2Side<'a> {
    Variable(Point),
    Fixed(&'a G2Prepared<BnParams>, usize),
}

fn next_line(p: &mut Prog, side: &mut G2Side, add: Option<(V, V)>, two_inv: V, coeff_b: V) -> Line {
    match side {
        G2Side::Variable(r) => match add {
            None => double_step(p, r, two_inv, coeff_b),
            Some((qx, qy)) => add_step(p, r, qx, qy),
        },
        G2Side::Fixed(prep, k) => {
            let (c0, c1, c2) = prep.ell_coeffs[*k];
            *k += 1;
            [p.c(fq2(&c0)), p.c(fq2(&c1)), p.c(fq2(&c2))]
        }
    }
}

fn verifier(p: &mut Prog, vk: &VerifyingKey<Bn254>, b_native: &G2Affine) -> (V, V) {
    let pvk = prepare_verifying_key(vk);
    let (ax, ay) = (p.read(0, 32), p.read(32, 32));
    let (bx, by) = (p.read(64, 64), p.read(128, 64));
    let (cx, cy) = (p.read(192, 32), p.read(224, 32));
    let scalars: Vec<V> = (0..vk.gamma_abc_g1.len() - 1).map(|i| p.read(256 + 32 * i, 32)).collect();
    let three = p.c(fq(&Fq::from(3u8)));
    on_curve(p, ax, ay, three, "A is on the curve");
    let b_twist = p.c(fq2(&ark_bn254::g2::Config::COEFF_B));
    on_curve(p, bx, by, b_twist, "B is on the twist");
    on_curve(p, cx, cy, three, "C is on the curve");

    let (icx, icy) = public_input_point(p, vk, &scalars);
    p.checkpoint(icx, "public input point x");
    p.checkpoint(icy, "public input point y");

    let two_inv = p.c(fq(&Fq::from(2u8).inverse().unwrap()));
    let coeff_b = p.c(fq2(&ark_bn254::g2::Config::COEFF_B));
    let one = p.c(fq(&Fq::one()));
    let neg_by = p.neg(by);
    let mut sides = [
        (ax, ay, G2Side::Variable([bx, by, one])),
        (icx, icy, G2Side::Fixed(&pvk.gamma_g2_neg_pc, 0)),
        (cx, cy, G2Side::Fixed(&pvk.delta_g2_neg_pc, 0)),
    ];
    let mut b_lines = vec![];
    let mut f = p.c(fq12(&Fq12::one()));
    let count = BnParams::ATE_LOOP_COUNT;
    for i in (1..count.len()).rev() {
        if i != count.len() - 1 {
            f = p.sq(f);
        }
        for (px, py, side) in sides.iter_mut() {
            let line = next_line(p, side, None, two_inv, coeff_b);
            if matches!(side, G2Side::Variable(_)) {
                b_lines.push(line);
            }
            f = ell(p, f, line, *px, *py);
        }
        let bit = count[i - 1];
        if bit == 1 || bit == -1 {
            let q = if bit == 1 { (bx, by) } else { (bx, neg_by) };
            for (px, py, side) in sides.iter_mut() {
                let line = next_line(p, side, Some(q), two_inv, coeff_b);
                if matches!(side, G2Side::Variable(_)) {
                    b_lines.push(line);
                }
                f = ell(p, f, line, *px, *py);
            }
        }
    }
    let q1 = {
        let x = conj2(p, bx);
        let kx = p.c(fq2(&BnParams::TWIST_MUL_BY_Q_X));
        let x = p.mul(x, kx);
        let y = conj2(p, by);
        let ky = p.c(fq2(&BnParams::TWIST_MUL_BY_Q_Y));
        (x, p.mul(y, ky))
    };
    let q2 = {
        let x = conj2(p, q1.0);
        let kx = p.c(fq2(&BnParams::TWIST_MUL_BY_Q_X));
        let x = p.mul(x, kx);
        let y = conj2(p, q1.1);
        let ky = p.c(fq2(&BnParams::TWIST_MUL_BY_Q_Y));
        let y = p.mul(y, ky);
        (x, p.neg(y))
    };
    for q in [q1, q2] {
        for (px, py, side) in sides.iter_mut() {
            let line = next_line(p, side, Some(q), two_inv, coeff_b);
            if matches!(side, G2Side::Variable(_)) {
                b_lines.push(line);
            }
            f = ell(p, f, line, *px, *py);
        }
    }
    let expected: Vec<_> = G2Prepared::<BnParams>::from(*b_native).ell_coeffs;
    assert_eq!(b_lines.len(), expected.len());
    for (line, (c0, c1, c2)) in b_lines.iter().zip(&expected) {
        for (v, e) in line.iter().zip([c0, c1, c2]) {
            assert_eq!(decode(&p.val[*v]), decode(&fq2(e)), "B line coefficients differ from arkworks");
        }
    }
    p.checkpoint(f, "Miller loop");
    let result = final_exponentiation(p, f);
    let target = p.c(fq12(&pvk.alpha_g1_beta_g2));
    (result, target)
}

fn payload(proof: &Proof<Bn254>, inputs: &[Vec<u8>]) -> Vec<u8> {
    [fq(&proof.a.x), fq(&proof.a.y), fq2(&proof.b.x), fq2(&proof.b.y), fq(&proof.c.x), fq(&proof.c.y), inputs.concat()].concat()
}

fn build(vk: &VerifyingKey<Bn254>, proof: &Proof<Bn254>, inputs: &[Vec<u8>], expect_valid: bool) -> Prog {
    let mut p = Prog { ins: vec![], val: vec![], payload: payload(proof, inputs) };
    let (result, target) = verifier(&mut p, vk, &proof.b);
    // The VM must always check equality, even when the native pairing is expected to fail.
    assert_eq!(p.val[result] == p.val[target], expect_valid, "unexpected native pairing result");
    p.emit(Ins::Check(result, target, "pairing equation".into()), vec![]);
    p
}

fn run(redeem: &[u8], payload: &[u8]) -> (Result<(), TxScriptError>, u64, Transaction) {
    let spk = pay_to_script_hash_script(redeem);
    let mut sig = vec![];
    push_data(&mut sig, redeem);
    let utxo = UtxoEntry::new(1_000_000_000, spk.clone(), 0, false, None);
    let input =
        TransactionInput::new_with_compute_budget(TransactionOutpoint::new(TransactionId::from_bytes([7; 32]), 0), sig, u64::MAX, 0);
    let output = TransactionOutput { value: 999_000_000, script_public_key: spk, covenant: None };
    let tx = Transaction::new(1, vec![input], vec![output], 0, SUBNETWORK_ID_NATIVE, 0, payload.to_vec());
    let cache = Cache::new(10);
    let reused = SigHashReusedValuesUnsync::new();
    let populated = MutableTransaction::with_entries(tx.clone(), vec![utxo.clone()]);
    let verifiable = populated.as_verifiable();
    let mut vm = TxScriptEngine::from_transaction_input_with_script_units_limit(
        &verifiable,
        &tx.inputs[0],
        0,
        &utxo,
        EngineCtx::new(&cache).with_reused(&reused).with_pq_opcodes(true),
        Default::default(),
        ScriptUnits(u64::MAX),
    );
    let result = vm.execute();
    (result, vm.used_script_units().0, tx)
}

fn explain(labels: &[String], r: &Result<(), TxScriptError>) -> String {
    match r {
        Err(TxScriptError::OutOfBoundsSubstring(start, _, _)) if *start as i64 >= FAIL_BASE => {
            labels[((*start as i64 - FAIL_BASE) / 2) as usize].clone()
        }
        other => format!("{other:?}"),
    }
}

#[test]
fn risc0_groth16_vector_verifies_with_field_opcodes() {
    let vk = VerifyingKey::<Bn254>::deserialize_compressed(&unhex(VK)[..]).unwrap();
    let proof = Proof::<Bn254>::deserialize_compressed(&unhex(PROOF)[..]).unwrap();
    let inputs: Vec<Vec<u8>> = INPUTS.iter().map(|h| unhex(h)).collect();
    let frs: Vec<Fr> = inputs.iter().map(|b| Fr::from_le_bytes_mod_order(b)).collect();
    assert!(Groth16::<Bn254>::verify_proof(&prepare_verifying_key(&vk), &proof, &frs).unwrap(), "arkworks rejects the vector");

    let p = build(&vk, &proof, &inputs, true);
    let pvk = prepare_verifying_key(&vk);
    let ic = Groth16::<Bn254>::prepare_inputs(&pvk, &frs).unwrap().into_affine();
    let miller =
        Bn254::multi_miller_loop([proof.a, ic, proof.c], [proof.b.into(), pvk.gamma_g2_neg_pc.clone(), pvk.delta_g2_neg_pc.clone()]);
    for ins in &p.ins {
        if let Ins::Checkpoint(v, label) = ins {
            let expected = match label.as_str() {
                "public input point x" => Some(fq(&ic.x)),
                "public input point y" => Some(fq(&ic.y)),
                "Miller loop" => Some(fq12(&miller.0)),
                _ => None,
            };
            if let Some(e) = expected {
                assert_eq!(p.val[*v], e, "native {label} differs from arkworks");
            }
        }
    }

    let (debug_script, labels, _) = compile(&p, true);
    let (r, _, _) = run(&debug_script, &p.payload);
    assert!(r.is_ok(), "debug verifier: {}", explain(&labels, &r));

    let (script, _, peak) = compile(&p, false);
    let started = std::time::Instant::now();
    let (r, units, tx) = run(&script, &p.payload);
    let elapsed = started.elapsed();
    assert_eq!(r, Ok(()), "verifier rejected a valid proof");

    let field_ops = p.ins.iter().filter(|i| matches!(i, Ins::Op(..))).count();
    let mut moved = proof.clone();
    moved.a = (proof.a + G1Affine::generator()).into_affine();
    let mut wrong_input = inputs.clone();
    wrong_input[4][0] ^= 1;
    let mut off_curve = p;
    off_curve.payload[128] ^= 1;

    // Changing A or the public inputs changes both the inverse hints and the debug checkpoints.
    for (what, case, expected) in [
        ("a different valid A", build(&vk, &moved, &inputs, false), "pairing equation"),
        ("a changed public input", build(&vk, &proof, &wrong_input, false), "pairing equation"),
        ("B off the twist", off_curve, "B is on the twist"),
    ] {
        let (r, _, _) = run(&script, &case.payload);
        assert_eq!(r, Err(TxScriptError::VerifyError), "{what}");
        let (debug_script, labels, _) = compile(&case, true);
        let (r, _, _) = run(&debug_script, &case.payload);
        assert_eq!(explain(&labels, &r), expected, "{what}");
    }

    println!("verifier script: {} bytes, {} field operations, peak stack {peak}", script.len(), field_ops);
    let masses = MassCalculator::new_with_consensus_params(&MAINNET_PARAMS).calc_non_contextual_masses(&tx);
    let budget = units.saturating_sub(9_999).div_ceil(10_000);
    let compute = masses.compute_mass + budget * 100;
    let limits = MAINNET_PARAMS.block_mass_limits;
    println!("script units: {units}, compute budget {budget}, input maximum {}", u16::MAX);
    println!(
        "transaction: {} bytes, compute mass {compute}, transient mass {} ({:.1}% of the block transient limit)",
        transaction_estimated_serialized_size(&tx),
        masses.transient_mass,
        100.0 * masses.transient_mass as f64 / limits.transient as f64
    );
    println!("mainnet block limits: compute mass {}, transient mass {}", limits.compute, limits.transient);
    println!("verification time: {elapsed:?}");
}
