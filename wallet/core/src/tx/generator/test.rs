#![allow(clippy::inconsistent_digit_grouping)]

use crate::error::Error;
use crate::result::Result;
use crate::tx::{Fees, MassCalculator, PaymentDestination, PaymentOutput, PaymentOutputs};
use crate::utils::kaspa_to_sompi;
use crate::utxo::UtxoEntryReference;
use kaspa_addresses::Address;
use kaspa_consensus_core::config::params::Params;
use kaspa_consensus_core::mass::UtxoCell;
use kaspa_consensus_core::network::{NetworkId, NetworkType};
use kaspa_consensus_core::tx::{ComputeCommit, CovenantBinding, Transaction};
use kaspa_hashes::Hash;
use rand::prelude::*;
use std::cell::RefCell;
use std::fmt::Debug;
use std::rc::Rc;
use workflow_log::style;

use super::*;

const DISPLAY_LOGS: bool = true;
const DISPLAY_EXPECTED: bool = true;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Sompi(u64);

#[derive(Clone, Copy)]
struct Kaspa(f64);

impl Debug for Kaspa {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let sompi: Sompi = self.into();
        write!(f, "{}", sompi.0)
    }
}

impl From<Kaspa> for Sompi {
    fn from(kaspa: Kaspa) -> Self {
        Sompi(kaspa_to_sompi(kaspa.0))
    }
}

impl From<&Kaspa> for Sompi {
    fn from(kaspa: &Kaspa) -> Self {
        Sompi(kaspa_to_sompi(kaspa.0))
    }
}

#[derive(Debug)]
enum FeesExpected {
    None,
    Sender(u64),
    Receiver(u64),
}

impl FeesExpected {
    fn sender<T: Into<Sompi>>(v: T) -> Self {
        let sompi: Sompi = v.into();
        FeesExpected::Sender(sompi.0)
    }
    fn receiver<T: Into<Sompi>>(v: T) -> Self {
        let sompi: Sompi = v.into();
        FeesExpected::Receiver(sompi.0)
    }
}

trait PendingTransactionExtension {
    #[allow(dead_code)]
    fn tuple(self) -> (PendingTransaction, Transaction);
    fn expect<SOMPI>(self, expected: &Expected<SOMPI>) -> Self
    where
        SOMPI: Into<Sompi> + Debug + Copy;
    fn validate(self) -> Self;
    fn accumulate(self, accumulator: &mut Accumulator) -> Self;
}

impl PendingTransactionExtension for PendingTransaction {
    fn tuple(self) -> (PendingTransaction, Transaction) {
        let tx = self.transaction();
        (self, tx)
    }
    fn expect<SOMPI>(self, expected: &Expected<SOMPI>) -> Self
    where
        SOMPI: Into<Sompi> + Debug + Copy,
    {
        expect(&self, expected);
        self
    }
    fn validate(self) -> Self {
        validate(&self);
        self
    }
    fn accumulate(self, accumulator: &mut Accumulator) -> Self {
        accumulator.list.push(self.clone());
        self
    }
}

trait GeneratorSummaryExtension {
    fn check(self, accumulator: &Accumulator) -> Self;
}

impl GeneratorSummaryExtension for GeneratorSummary {
    fn check(self, accumulator: &Accumulator) -> Self {
        assert_eq!(self.number_of_generated_transactions, accumulator.list.len(), "number of generated transactions");
        assert_eq!(
            self.aggregated_utxos,
            accumulator.list.iter().map(|pt| pt.utxo_entries().len()).sum::<usize>(),
            "number of utxo entries"
        );
        let aggregated_fees = accumulator.list.iter().map(|pt| pt.fees()).sum::<u64>();
        assert_eq!(self.aggregate_fees, aggregated_fees, "aggregated fees");
        self
    }
}

trait FeesExtension {
    fn sender<T: Into<Sompi>>(v: T) -> Self;
    fn receiver<T: Into<Sompi>>(v: T) -> Self;
}

impl FeesExtension for Fees {
    fn sender<T: Into<Sompi>>(v: T) -> Self {
        let sompi: Sompi = v.into();
        Fees::SenderPays(sompi.0)
    }
    fn receiver<T: Into<Sompi>>(v: T) -> Self {
        let sompi: Sompi = v.into();
        Fees::ReceiverPays(sompi.0)
    }
}

trait GeneratorExtension {
    fn harness(self) -> Rc<Harness>;
}

impl GeneratorExtension for Generator {
    fn harness(self) -> Rc<Harness> {
        Harness::new(self)
    }
}

fn test_network_id() -> NetworkId {
    // TODO make this configurable
    NetworkId::with_suffix(NetworkType::Testnet, 10)
}

#[derive(Default)]
struct Accumulator {
    list: Vec<PendingTransaction>,
}

#[derive(Debug)]
pub(crate) struct Expected<SOMPI: Into<Sompi>> {
    is_final: bool,
    input_count: usize,
    aggregate_input_value: SOMPI,
    output_count: usize,
    priority_fees: FeesExpected,
}

fn validate(pt: &PendingTransaction) {
    let network_params = pt.generator().network_params();
    let tx = pt.transaction();

    let aggregate_input_value = pt.utxo_entries().values().map(|o| o.amount()).sum::<u64>();
    let aggregate_output_value = tx.outputs.iter().map(|o| o.value).sum::<u64>();
    assert_ne!(
        aggregate_input_value, aggregate_output_value,
        "[validate] aggregate input and output values can not be the same due to fees"
    );

    let calc = MassCalculator::new(&pt.network_type().into());
    let additional_mass = if pt.is_final() { 0 } else { network_params.additional_compound_transaction_mass() };
    let utxo_entries = pt.utxo_entries().values().cloned().collect::<Vec<_>>();
    let masses = calc.calc_unsigned_consensus_transaction_masses(&tx, &utxo_entries, pt.minimum_signatures()).unwrap();
    let storage_mass = masses.contextual.storage_mass;
    let calculated_mass = calc.calc_standard_mass(&masses) + additional_mass;

    assert_eq!(pt.inner.mass, calculated_mass, "pending transaction mass does not match calculated mass");
    assert_eq!(tx.storage_mass(), storage_mass, "transaction storage mass commitment does not match calculated storage mass");
}

fn expect<SOMPI>(pt: &PendingTransaction, expected: &Expected<SOMPI>)
where
    SOMPI: Into<Sompi> + Debug + Copy,
{
    let network_params = pt.generator().network_params();
    let tx = pt.transaction();

    let aggregate_input_value = pt.utxo_entries().values().map(|o| o.amount()).sum::<u64>();
    let aggregate_output_value = tx.outputs.iter().map(|o| o.value).sum::<u64>();
    assert_ne!(aggregate_input_value, aggregate_output_value, "aggregate input and output values can not be the same due to fees");
    assert_eq!(pt.is_final(), expected.is_final, "expected final transaction");

    let expected_aggregate_input_value: Sompi = expected.aggregate_input_value.into();
    assert_eq!(tx.inputs.len(), expected.input_count, "expected input count");
    assert_eq!(aggregate_input_value, expected_aggregate_input_value.0, "expected aggregate input value");
    assert_eq!(tx.outputs.len(), expected.output_count, "expected output count");

    let pt_fees = pt.fees();
    let calc = MassCalculator::new(&pt.network_type().into());
    let additional_mass = if pt.is_final() { 0 } else { network_params.additional_compound_transaction_mass() };

    let utxo_entries = pt.utxo_entries().values().cloned().collect::<Vec<_>>();
    let masses = calc.calc_unsigned_consensus_transaction_masses(&tx, &utxo_entries, pt.minimum_signatures()).unwrap();
    let storage_mass = masses.contextual.storage_mass;
    if DISPLAY_LOGS && storage_mass != 0 {
        println!(
            "calculated storage mass: {} calculated_compute_mass: {} calculated_transient_mass: {}",
            storage_mass, masses.non_contextual.compute_mass, masses.non_contextual.transient_mass
        );
    }

    let calculated_mass = calc.calc_standard_mass(&masses) + additional_mass;
    // Minimum standard relay fee is based on non-contextual relay mass.
    let calculated_fees = calc.calc_minimum_relay_fee_with_additional_mass(&masses, additional_mass);

    if storage_mass != 0 {
        println!("PT outputs: {}", tx.outputs.len());
        println!("PT storage mass: {:?}", storage_mass);
    }

    assert_eq!(pt.inner.mass, calculated_mass, "pending transaction mass does not match calculated mass");
    assert_eq!(tx.storage_mass(), storage_mass, "transaction storage mass commitment does not match calculated storage mass");

    match expected.priority_fees {
        FeesExpected::Sender(priority_fees) => {
            let total_fees_expected = priority_fees + calculated_fees;
            assert!(
                total_fees_expected <= pt_fees,
                "[Fees SENDER] total fees expected: {} are greater than the PT fees: {}",
                total_fees_expected,
                pt_fees
            );

            // test that fee difference is below dust value as this condition can
            // occur if a dust output has been consumed to fees, resulting in
            // mismatch between calculated fees and PT fees
            let dust_disposal_fees = pt_fees - total_fees_expected;
            if !calc.is_dust(dust_disposal_fees) {
                panic!(
                    "[Fees SENDER] dust_disposal_fees test failure - pt fees: {pt_fees}  expected fees: {total_fees_expected} difference: {dust_disposal_fees}"
                );
            }

            assert_eq!(
                aggregate_input_value,
                aggregate_output_value + pt_fees,
                "aggregate input value vs total output value with fees"
            );
        }
        FeesExpected::Receiver(priority_fees) => {
            let total_fees_expected = priority_fees + calculated_fees;
            assert!(
                total_fees_expected <= pt_fees,
                "[Fees RECEIVER] total fees expected: {} is greater than PT fees: {}",
                total_fees_expected,
                pt_fees
            );

            // test that fee difference is below dust value as this condition can
            // occur if a dust output has been consumed to fees, resulting in
            // mismatch between calculated fees and PT fees
            let dust_disposal_fees = pt_fees - total_fees_expected;
            if !calc.is_dust(dust_disposal_fees) {
                panic!(
                    "[Fees RECEIVER] dust_disposal_fees test failure - pt fees: {pt_fees}  expected fees: {total_fees_expected} difference: {dust_disposal_fees}"
                );
            }

            assert_eq!(
                aggregate_input_value - pt_fees,
                aggregate_output_value,
                "aggregate input value without fees vs total output value with fees"
            );
        }
        FeesExpected::None => {
            assert!(calculated_fees <= pt_fees, "total fees expected: {} is greater than PT fees: {}", calculated_fees, pt_fees);

            // test that fee difference is below dust value as this condition can
            // occur if a dust output has been consumed to fees, resulting in
            // mismatch between calculated fees and PT fees
            let dust_disposal_fees = pt_fees - calculated_fees;
            if !calc.is_dust(dust_disposal_fees) {
                panic!(
                    "[Fees NONE] dust_disposal_fees test failure - pt fees: {pt_fees}  calculated fees: {calculated_fees} difference: {dust_disposal_fees}"
                );
            }

            let total_output_with_fees = aggregate_output_value + pt_fees;
            assert_eq!(aggregate_input_value, total_output_with_fees, "aggregate input value vs total output value with fees");
        }
    };
}

pub(crate) struct Harness {
    generator: Generator,
    accumulator: RefCell<Accumulator>,
}

impl Harness {
    pub fn new(generator: Generator) -> Rc<Self> {
        Rc::new(Harness { generator, accumulator: RefCell::new(Accumulator::default()) })
    }

    pub fn fetch<SOMPI>(self: &Rc<Self>, expected: &Expected<SOMPI>) -> Rc<Self>
    where
        SOMPI: Into<Sompi> + Debug + Copy,
    {
        if DISPLAY_LOGS {
            println!("{}", style(format!("fetch - checking transaction: {}", self.accumulator.borrow().list.len())).magenta());

            if DISPLAY_EXPECTED {
                println!("{:#?}", expected);
            }
        }
        self.generator.generate_transaction().unwrap().unwrap().accumulate(&mut self.accumulator.borrow_mut()).expect(expected);
        self.clone()
    }

    pub fn drain<SOMPI>(self: &Rc<Self>, count: usize, expected: &Expected<SOMPI>) -> Rc<Self>
    where
        SOMPI: Into<Sompi> + Debug + Copy,
    {
        for _n in 0..count {
            if DISPLAY_LOGS {
                println!(
                    "{}",
                    style(format!("drain checking transaction: {} ({})", _n, self.accumulator.borrow().list.len())).magenta()
                );
            }
            self.generator.generate_transaction().unwrap().unwrap().accumulate(&mut self.accumulator.borrow_mut()).expect(expected);
        }
        self.clone()
    }

    pub fn accumulate(self: &Rc<Self>, count: usize) -> Rc<Self> {
        for _n in 0..count {
            if DISPLAY_LOGS {
                println!(
                    "{}",
                    style(format!("accumulate gathering transaction: {} ({})", _n, self.accumulator.borrow().list.len())).magenta()
                );
            }
            let ptx = self.generator.generate_transaction().unwrap().unwrap();
            ptx.accumulate(&mut self.accumulator.borrow_mut());
        }
        // println!("accumulated `{}` transactions", self.accumulator.borrow().list.len());
        self.clone()
    }

    pub fn validate(self: &Rc<Self>) -> Rc<Self> {
        while let Some(pt) = self.generator.generate_transaction().unwrap() {
            pt.accumulate(&mut self.accumulator.borrow_mut()).validate();
        }
        self.clone()
    }

    pub fn finalize(self: Rc<Self>) {
        let pt = self.generator.generate_transaction().unwrap();
        if pt.is_some() {
            let mut pending = self.generator.generate_transaction().unwrap();
            let mut count = 1;
            while pending.is_some() {
                count += 1;
                pending = self.generator.generate_transaction().unwrap();
            }

            panic!("received extra `{}` unexpected transactions", count);
        }
        let summary = self.generator.summary();
        if DISPLAY_LOGS {
            println!("{:#?}", summary);
        }
        summary.check(&self.accumulator.borrow());
    }

    pub fn insufficient_funds(self: Rc<Self>) {
        match &self.generator.generate_transaction() {
            Ok(_pt) => {
                panic!("expected insufficient funds, instead received a transaction");
            }
            Err(err) => {
                assert!(matches!(&err, Error::InsufficientFunds { .. }), "expecting insufficient funds error, received: {:?}", err);
            }
        }
    }
}

pub(crate) fn generator<T, F>(
    network_id: NetworkId,
    head: &[f64],
    tail: &[f64],
    fee_rate: Option<f64>,
    fees: Fees,
    outputs: &[(F, T)],
) -> Result<Generator>
where
    T: Into<Sompi> + Clone,
    F: FnOnce(NetworkType) -> Address + Clone,
{
    let outputs = outputs
        .iter()
        .map(|(address, amount)| {
            let sompi: Sompi = (*amount).clone().into();
            (address.clone()(network_id.into()), sompi.0)
        })
        .collect::<Vec<_>>();
    make_generator(network_id, head, tail, fee_rate, fees, change_address, PaymentOutputs::from(outputs.as_slice()).into())
}

pub(crate) fn make_generator<F>(
    network_id: NetworkId,
    head: &[f64],
    tail: &[f64],
    fee_rate: Option<f64>,
    fees: Fees,
    change_address: F,
    final_transaction_destination: PaymentDestination,
) -> Result<Generator>
where
    F: FnOnce(NetworkType) -> Address,
{
    make_generator_with_payload(network_id, head, tail, fee_rate, fees, change_address, final_transaction_destination, None)
}

pub(crate) fn make_generator_with_payload<F>(
    network_id: NetworkId,
    head: &[f64],
    tail: &[f64],
    fee_rate: Option<f64>,
    fees: Fees,
    change_address: F,
    final_transaction_destination: PaymentDestination,
    final_transaction_payload: Option<Vec<u8>>,
) -> Result<Generator>
where
    F: FnOnce(NetworkType) -> Address,
{
    let mut values = head.to_vec();
    values.extend(tail);

    let utxo_entries: Vec<UtxoEntryReference> = values.into_iter().map(kaspa_to_sompi).map(UtxoEntryReference::simulated).collect();
    let multiplexer = None;
    let minimum_signatures = 1;
    let utxo_iterator: Box<dyn Iterator<Item = UtxoEntryReference> + Send + Sync + 'static> = Box::new(utxo_entries.into_iter());
    let priority_utxo_entries = None;
    let source_utxo_context = None;
    let destination_utxo_context = None;
    let final_priority_fee = fees;
    let change_address = change_address(network_id.into());

    let settings = GeneratorSettings {
        version: 0,
        network_id,
        multiplexer,
        compute_commit: ComputeCommit::SigopCount(1.into()),
        minimum_signatures,
        change_address,
        utxo_iterator,
        source_utxo_context,
        priority_utxo_entries,
        destination_utxo_context,
        fee_rate,
        final_transaction_priority_fee: final_priority_fee,
        final_transaction_destination,
        final_transaction_payload,
    };

    Generator::try_new(settings, None, None)
}

pub(crate) fn change_address(network_type: NetworkType) -> Address {
    match network_type {
        NetworkType::Mainnet => Address::try_from("kaspa:qpauqsvk7yf9unexwmxsnmg547mhyga37csh0kj53q6xxgl24ydxjsgzthw5j").unwrap(),
        NetworkType::Testnet => Address::try_from("kaspatest:qqz22l98sf8jun72rwh5rqe2tm8lhwtdxdmynrz4ypwak427qed5juktjt7ju").unwrap(),
        _ => unreachable!("network type not supported"),
    }
}

pub(crate) fn output_address(network_type: NetworkType) -> Address {
    match network_type {
        NetworkType::Mainnet => Address::try_from("kaspa:qrd9efkvg3pg34sgp6ztwyv3r569qlc43wa5w8nfs302532dzj47knu04aftm").unwrap(),
        NetworkType::Testnet => Address::try_from("kaspatest:qqrewmx4gpuekvk8grenkvj2hp7xt0c35rxgq383f6gy223c4ud5s58ptm6er").unwrap(),
        _ => unreachable!("network type not supported"),
    }
}

#[test]
fn test_generator_empty_utxo_noop() -> Result<()> {
    let generator = make_generator(test_network_id(), &[], &[], None, Fees::None, change_address, PaymentDestination::Change).unwrap();
    let tx = generator.generate_transaction().unwrap();
    assert!(tx.is_none());
    Ok(())
}

#[test]
fn test_generator_sweep_single_utxo_noop() -> Result<()> {
    let generator = make_generator(test_network_id(), &[10.0], &[], None, Fees::None, change_address, PaymentDestination::Change)
        .expect("single UTXO input: generator");
    let tx = generator.generate_transaction().unwrap();
    assert!(tx.is_none());
    Ok(())
}

#[test]
fn test_generator_sweep_two_utxos() -> Result<()> {
    make_generator(test_network_id(), &[10.0, 10.0], &[], None, Fees::None, change_address, PaymentDestination::Change)
        .expect("merge 2 UTXOs without fees: generator")
        .harness()
        .fetch(&Expected {
            is_final: true,
            input_count: 2,
            aggregate_input_value: Kaspa(20.0),
            output_count: 1,
            priority_fees: FeesExpected::None,
        })
        .finalize();
    Ok(())
}

#[test]
fn test_generator_sweep_two_utxos_with_priority_fees_rejection() -> Result<()> {
    let generator = make_generator(
        test_network_id(),
        &[10.0, 10.0],
        &[],
        None,
        Fees::sender(Kaspa(5.0)),
        change_address,
        PaymentDestination::Change,
    );
    match generator {
        Err(Error::GeneratorFeesInSweepTransaction) => {}
        _ => panic!("merge 2 UTXOs with fees must fail generator creation"),
    }
    Ok(())
}

#[test]
fn test_generator_large_payload_min_relay_fee() -> Result<()> {
    let network_id = test_network_id();
    let harness = make_generator_with_payload(
        network_id,
        &[1.0; 19],
        &[],
        None,
        Fees::sender(Kaspa(0.0)),
        change_address,
        PaymentOutputs::from([(output_address(network_id.into()), kaspa_to_sompi(18.0))].as_slice()).into(),
        Some(vec![0; 20_000]),
    )
    .unwrap()
    .harness()
    .fetch(&Expected {
        is_final: true,
        input_count: 19,
        aggregate_input_value: Kaspa(19.0),
        output_count: 2,
        priority_fees: FeesExpected::sender(Kaspa(0.0)),
    });

    let pt = harness.accumulator.borrow().list[0].clone();
    let tx = pt.transaction();
    let calc = MassCalculator::new(&network_id.into());
    let utxo_entries = pt.utxo_entries().values().cloned().collect::<Vec<_>>();
    let masses = calc.calc_unsigned_consensus_transaction_masses(&tx, &utxo_entries, pt.minimum_signatures())?;
    let mempool_minimum_fee = calc.calc_minimum_relay_fee(&masses);
    assert!(pt.fees() >= mempool_minimum_fee, "large payloads must cover the mempool transient fee floor");

    harness.finalize();

    Ok(())
}

#[test]
fn test_generator_storage_mass_does_not_increase_base_fee() -> Result<()> {
    let network_id = test_network_id();
    let calc = MassCalculator::new(&network_id.into());
    let mut generated = Vec::new();

    for output_value in [5.0, 1.0] {
        let generator =
            generator(network_id, &[10.0], &[], None, Fees::sender(Kaspa(0.0)), [(output_address, Kaspa(output_value))].as_slice())?;
        let pt = generator.generate_transaction()?.expect("one final transaction");
        assert!(pt.is_final());
        assert_eq!(pt.transaction().outputs.len(), 2, "both cases should retain a change output");

        let tx = pt.transaction();
        let utxo_entries = pt.utxo_entries().values().cloned().collect::<Vec<_>>();
        let masses = calc.calc_unsigned_consensus_transaction_masses(&tx, &utxo_entries, pt.minimum_signatures())?;
        assert_eq!(pt.fees(), calc.calc_minimum_relay_fee(&masses));
        generated.push((pt.fees(), masses));
    }

    let (balanced_fee, balanced_masses) = &generated[0];
    let (small_output_fee, small_output_masses) = &generated[1];
    assert_eq!(balanced_masses.non_contextual, small_output_masses.non_contextual);
    assert!(small_output_masses.contextual.storage_mass > balanced_masses.contextual.storage_mass);
    assert!(calc.calc_standard_mass(small_output_masses) > calc.calc_standard_mass(balanced_masses));
    assert_eq!(balanced_fee, small_output_fee, "storage mass must not raise the generator's base fee");

    Ok(())
}

#[test]
fn test_generator_compound_200k_10kas_transactions() -> Result<()> {
    generator(
        test_network_id(),
        &[10.0; 200_000],
        &[],
        None,
        Fees::sender(Kaspa(5.0)),
        [(output_address, Kaspa(190_000.0))].as_slice(),
    )
    .unwrap()
    .harness()
    .validate()
    .finalize();

    Ok(())
}

#[test]
fn test_generator_fee_rate_compound_200k_10kas_transactions() -> Result<()> {
    generator(
        test_network_id(),
        &[10.0; 200_000],
        &[],
        Some(100.0),
        Fees::sender(Sompi(0)),
        [(output_address, Kaspa(190_000.0))].as_slice(),
    )
    .unwrap()
    .harness()
    .validate()
    .finalize();

    Ok(())
}

#[test]
fn test_generator_compound_100k_random_transactions() -> Result<()> {
    let mut rng = StdRng::seed_from_u64(0);
    let inputs: Vec<f64> = (0..100_000).map(|_| rng.gen_range(0.001..10.0)).collect();
    let total = inputs.iter().sum::<f64>();
    // The generated tree uses roughly 225 block-equivalents, so 150 KAS leaves
    // enough room at the 0.5 KAS/block relay floor.
    let outputs = [(output_address, Kaspa(total - 150.0))];
    generator(test_network_id(), &inputs, &[], None, Fees::sender(Kaspa(5.0)), outputs.as_slice())
        .unwrap()
        .harness()
        .validate()
        .finalize();

    Ok(())
}

#[test]
fn test_generator_random_outputs() -> Result<()> {
    let mut rng = StdRng::seed_from_u64(0);
    let outputs: Vec<f64> = (0..30).map(|_| rng.gen_range(1.0..10.0)).collect();
    let total = outputs.iter().sum::<f64>();
    let outputs: Vec<_> = outputs.into_iter().map(|v| (output_address, Kaspa(v))).collect();

    generator(test_network_id(), &[total + 100.0], &[], None, Fees::sender(Kaspa(5.0)), outputs.as_slice())
        .unwrap()
        .harness()
        .validate()
        .finalize();

    Ok(())
}

#[test]
fn test_generator_dust_1_1() -> Result<()> {
    generator(
        test_network_id(),
        &[10.0; 20],
        &[],
        None,
        Fees::sender(Kaspa(5.0)),
        [(output_address, Kaspa(1.0)), (output_address, Kaspa(1.0))].as_slice(),
    )
    .unwrap()
    .harness()
    .fetch(&Expected {
        is_final: true,
        input_count: 4,
        aggregate_input_value: Kaspa(40.0),
        output_count: 3,
        priority_fees: FeesExpected::sender(Kaspa(5.0)),
    })
    .finalize();

    Ok(())
}

#[test]
fn test_generator_inputs_2_outputs_2_fees_exclude() -> Result<()> {
    generator(
        test_network_id(),
        &[10.0; 2],
        &[],
        None,
        Fees::sender(Kaspa(5.0)),
        [(output_address, Kaspa(10.0)), (output_address, Kaspa(1.0))].as_slice(),
    )
    .unwrap()
    .harness()
    .fetch(&Expected {
        is_final: true,
        input_count: 2,
        aggregate_input_value: Kaspa(20.0),
        output_count: 3,
        priority_fees: FeesExpected::sender(Kaspa(5.0)),
    })
    .finalize();

    Ok(())
}

#[test]
fn test_generator_inputs_500_outputs_1_fees_exclude_success() -> Result<()> {
    // generator(test_network_id(), &[10.0; 500], &[], Fees::sender(Kaspa(5.0)), [(output_address, Kaspa(4990.0))].as_slice())
    generator(test_network_id(), &[10.0; 500], &[], None, Fees::sender(Kaspa(0.0)), [(output_address, Kaspa(4990.0))].as_slice())
        .unwrap()
        .harness()
        .fetch(&Expected {
            is_final: false,
            input_count: 446,
            aggregate_input_value: Kaspa(4460.0),
            output_count: 1,
            priority_fees: FeesExpected::None,
        })
        .fetch(&Expected {
            is_final: false,
            input_count: 54,
            aggregate_input_value: Kaspa(540.0),
            output_count: 1,
            priority_fees: FeesExpected::None,
        })
        .fetch(&Expected {
            is_final: true,
            input_count: 2,
            aggregate_input_value: Sompi(499943978800),
            output_count: 2,
            // priority_fees: FeesExpected::sender(Kaspa(5.0)),
            priority_fees: FeesExpected::sender(Kaspa(0.0)),
        })
        .finalize();

    Ok(())
}

#[test]
fn test_generator_inputs_500_outputs_1_fees_include_success() -> Result<()> {
    generator(
        test_network_id(),
        &[1.0; 500],
        &[],
        None,
        Fees::receiver(Kaspa(5.0)),
        // [(output_address, Kaspa(500.0))].as_slice(),
        [(output_address, Kaspa(500.0))].as_slice(),
    )
    .unwrap()
    .harness()
    .fetch(&Expected {
        is_final: false,
        input_count: 446,
        aggregate_input_value: Kaspa(446.0),
        output_count: 1,
        priority_fees: FeesExpected::None,
    })
    .fetch(&Expected {
        is_final: false,
        input_count: 54,
        aggregate_input_value: Kaspa(54.0),
        output_count: 1,
        priority_fees: FeesExpected::None,
    })
    .fetch(&Expected {
        is_final: true,
        input_count: 2,
        aggregate_input_value: Sompi(49943978800),
        output_count: 1,
        priority_fees: FeesExpected::receiver(Kaspa(5.0)),
    })
    .finalize();

    Ok(())
}

#[test]
fn test_generator_inputs_500_outputs_1_fees_exclude_insufficient_funds() -> Result<()> {
    generator(test_network_id(), &[10.0; 500], &[], None, Fees::sender(Kaspa(5.0)), [(output_address, Kaspa(5000.0))].as_slice())
        .unwrap()
        .harness()
        .fetch(&Expected {
            is_final: false,
            input_count: 446,
            aggregate_input_value: Kaspa(4460.0),
            output_count: 1,
            priority_fees: FeesExpected::None,
        })
        .insufficient_funds();

    Ok(())
}

#[test]
fn test_generator_inputs_1k_outputs_2_fees_exclude() -> Result<()> {
    generator(test_network_id(), &[10.0; 1_000], &[], None, Fees::sender(Kaspa(5.0)), [(output_address, Kaspa(9_000.0))].as_slice())
        .unwrap()
        .harness()
        .drain(
            2,
            &Expected {
                is_final: false,
                input_count: 446,
                aggregate_input_value: Kaspa(4460.0),
                output_count: 1,
                priority_fees: FeesExpected::None,
            },
        )
        .fetch(&Expected {
            is_final: false,
            input_count: 9,
            aggregate_input_value: Kaspa(90.0),
            output_count: 1,
            priority_fees: FeesExpected::None,
        })
        .fetch(&Expected {
            is_final: true,
            input_count: 3,
            aggregate_input_value: Sompi(900899086400),
            output_count: 2,
            priority_fees: FeesExpected::receiver(Kaspa(5.0)),
        })
        .finalize();

    Ok(())
}

#[test]
fn test_generator_inputs_32k_outputs_2_fees_exclude() -> Result<()> {
    let f = 130.0;
    generator(
        test_network_id(),
        &[f; 32_747],
        &[],
        None,
        Fees::sender(Kaspa(10_000.0)),
        [(output_address, Kaspa(f * 32_747.0 - 10_050.0))].as_slice(),
    )
    .unwrap()
    .harness()
    .accumulate(75)
    .finalize();
    Ok(())
}

#[test]
fn test_generator_inputs_250k_outputs_2_sweep() -> Result<()> {
    let f = 130.0;
    let head = vec![f; 250_000];
    let generator = make_generator(test_network_id(), &head, &[], None, Fees::None, change_address, PaymentDestination::Change);
    generator.unwrap().harness().accumulate(564).finalize();
    Ok(())
}

#[test]
fn test_generator_fan_out_1() -> Result<()> {
    use kaspa_consensus_core::mass::calc_storage_mass;

    let network_id = test_network_id();
    let consensus_params = Params::from(network_id);

    let storage_mass = calc_storage_mass(
        false,
        [UtxoCell::new(1, 100000000), UtxoCell::new(1, 8723579967)].into_iter(),
        [UtxoCell::new(1, 20000000), UtxoCell::new(1, 25000000), UtxoCell::new(1, 31000000)].into_iter(),
        consensus_params.storage_mass_parameter,
    );

    println!("storage_mass: {:?}", storage_mass);

    // generator(test_network_id(), &[
    //     1.00000000,
    //     87.23579967,
    // ], &[], None, Fees::sender(Kaspa(1.0)), [
    //     (output_address, Kaspa(0.20000000)),
    //     (output_address, Kaspa(0.25000000)),
    //     (output_address, Kaspa(0.21000000)),
    // ].as_slice())
    //     .unwrap()
    //     .harness()
    //     // .accumulate(1)
    //     .fetch(&Expected {
    //         is_final: true,
    //         input_count: 2,
    //         aggregate_input_value: Kaspa(1.00000000 + 87.23579967),
    //         output_count: 4,
    //         priority_fees: FeesExpected::receiver(Kaspa(1.0)),
    //         // priority_fees: FeesExpected::None,
    //     })
    //     .finalize();

    Ok(())
}

#[test]
fn test_generator_should_pick_valid_alternative_utxo_after_storage_mass_rejection() -> Result<()> {
    generator(test_network_id(), &[0.21, 0.5], &[], None, Fees::sender(Sompi(0)), [(output_address, Kaspa(0.2))].as_slice())?
        .harness()
        .fetch(&Expected {
            is_final: true,
            input_count: 2,
            aggregate_input_value: Kaspa(0.71),
            output_count: 2,
            priority_fees: FeesExpected::None,
        })
        .finalize();

    Ok(())
}

#[test]
fn test_generator_absorbs_change_too_small_for_storage_mass() -> Result<()> {
    // The 0.002 KAS left over is above the dust threshold, but as a change output
    // its storage mass alone would exceed the transaction mass limit.
    generator(test_network_id(), &[100.0], &[], None, Fees::sender(Sompi(0)), [(output_address, Kaspa(99.998))].as_slice())?
        .harness()
        .fetch(&Expected {
            is_final: true,
            input_count: 1,
            aggregate_input_value: Kaspa(100.0),
            output_count: 1,
            priority_fees: FeesExpected::None,
        })
        .finalize();

    Ok(())
}

#[test]
fn test_generator_does_not_absorb_large_change_on_storage_mass_rejection() -> Result<()> {
    // The 0.02 KAS output uses nearly the entire storage mass limit, so adding the 1 KAS
    // change exceeds it. That change is valuable and must not be turned into a fee.
    let generator =
        generator(test_network_id(), &[1.02], &[], None, Fees::sender(Sompi(0)), [(output_address, Kaspa(0.02))].as_slice())?;

    assert!(matches!(generator.generate_transaction(), Err(Error::StorageMassExceedsMaximumTransactionMass { .. })));

    Ok(())
}

#[test]
fn test_generator_rejects_output_covenant_binding() {
    let network_id = test_network_id();
    let covenant = CovenantBinding::new(0, Hash::from_u64_word(1));
    let output = PaymentOutput::with_covenant(output_address(network_id.into()), kaspa_to_sompi(10.0), covenant.into());
    let destination = PaymentDestination::PaymentOutputs(PaymentOutputs { outputs: vec![output] });

    assert!(make_generator(network_id, &[20.0], &[], None, Fees::sender(Kaspa(0.0)), change_address, destination.clone()).is_err());
}

#[test]
fn test_generator_skips_utxos_with_defined_covenant_id() -> Result<()> {
    let network_id = test_network_id();
    let mut covenanted_utxo = UtxoEntryReference::simulated(kaspa_to_sompi(100.0)).as_ref().clone();
    covenanted_utxo.covenant_id = Some(Hash::from_u64_word(2));
    let covenanted_entry = UtxoEntryReference::from(covenanted_utxo);
    let selected_entry = UtxoEntryReference::simulated(kaspa_to_sompi(20.0));
    let output = PaymentOutput::new(output_address(network_id.into()), kaspa_to_sompi(10.0));
    let destination = PaymentDestination::PaymentOutputs(PaymentOutputs { outputs: vec![output] });

    let settings = GeneratorSettings {
        version: 0,
        network_id,
        multiplexer: None,
        compute_commit: ComputeCommit::SigopCount(1.into()),
        minimum_signatures: 1,
        change_address: change_address(network_id.into()),
        // covenant entry is first in the iterator, processed first by the generator
        utxo_iterator: Box::new(vec![covenanted_entry, selected_entry.clone()].into_iter()),
        source_utxo_context: None,
        priority_utxo_entries: None,
        destination_utxo_context: None,
        fee_rate: None,
        final_transaction_priority_fee: Fees::sender(Kaspa(0.0)),
        final_transaction_destination: destination,
        final_transaction_payload: None,
    };
    let generator = Generator::try_new(settings, None, None)?;
    let pending = generator.generate_transaction()?.expect("expected transaction");
    let tx = pending.transaction();

    assert_eq!(tx.inputs.len(), 1);
    assert_eq!(tx.inputs[0].previous_outpoint, selected_entry.utxo.outpoint.clone().into());

    Ok(())
}
