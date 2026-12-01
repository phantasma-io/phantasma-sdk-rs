//! Carbon wire formats and transaction builders.
//!
//! Carbon uses a different binary format from the VM. This module keeps
//! the low-level reader/writer, schema-aware dynamic values, token/NFT helper
//! structures, and signed transaction messages together so shared vectors can
//! validate byte-level parity against the reference SDKs.

use std::fmt;
use std::str::FromStr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use base64::Engine;
use bitflags::bitflags;
use num_bigint::BigInt;
use num_traits::{ToPrimitive, Zero};
use serde_json::Value;

use crate::binary::{ensure_u32_len, signed_word_256, signed_word_to_big_int};
use crate::crypto::{Address, AddressKind, PhantasmaKeys, PUBLIC_KEY_LENGTH, SIGNATURE_LENGTH};
use crate::encoding::decode_hex;
use crate::error::{builder, crypto, serialization, PhantasmaError, Result};
use crate::fees::{plan_and_sign_with_keys, PlanAndSignOptions};

pub trait CarbonSerializable: Sized {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()>;
    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self>;
}

pub fn serialize<T: CarbonSerializable>(value: &T) -> Result<Vec<u8>> {
    let mut writer = CarbonWriter::new();
    value.write_carbon(&mut writer)?;
    Ok(writer.into_bytes())
}

pub fn deserialize<T: CarbonSerializable>(data: impl AsRef<[u8]>) -> Result<T> {
    let mut reader = CarbonReader::new(data.as_ref());
    let value = T::read_carbon(&mut reader)?;
    reader.assert_eof()?;
    Ok(value)
}

macro_rules! fixed_bytes {
    ($name:ident, $size:expr) => {
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(pub [u8; $size]);

        impl $name {
            pub const SIZE: usize = $size;

            pub fn new(data: [u8; $size]) -> Self {
                Self(data)
            }

            pub fn try_from_slice(data: &[u8]) -> Result<Self> {
                let data: [u8; $size] = data.try_into().map_err(|_| {
                    PhantasmaError::Serialization(format!(
                        "{} length must be {}, got {}",
                        stringify!($name),
                        $size,
                        data.len()
                    ))
                })?;
                Ok(Self(data))
            }

            pub fn from_hex(value: &str) -> Result<Self> {
                Self::try_from_slice(&decode_hex(value)?)
            }

            pub fn as_bytes(&self) -> &[u8; $size] {
                &self.0
            }
        }

        impl AsRef<[u8]> for $name {
            fn as_ref(&self) -> &[u8] {
                &self.0
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}({})", stringify!($name), hex::encode(self.0))
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&hex::encode(self.0))
            }
        }

        impl From<[u8; $size]> for $name {
            fn from(value: [u8; $size]) -> Self {
                Self(value)
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self([0; $size])
            }
        }

        impl FromStr for $name {
            type Err = PhantasmaError;

            fn from_str(s: &str) -> Result<Self> {
                Self::from_hex(s)
            }
        }
    };
}

fixed_bytes!(Bytes16, 16);
fixed_bytes!(Bytes32, 32);
fixed_bytes!(Bytes64, 64);

pub const EMPTY_BYTES16: Bytes16 = Bytes16([0; 16]);
pub const EMPTY_BYTES32: Bytes32 = Bytes32([0; 32]);
pub const EMPTY_BYTES64: Bytes64 = Bytes64([0; 64]);
pub const SYSTEM_ADDRESS_NULL: Bytes32 = EMPTY_BYTES32;
pub const SYSTEM_ADDRESS_GAS_POOL: Bytes32 = Bytes32([
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
]);
pub const SYSTEM_ADDRESS_DATA_POOL: Bytes32 = Bytes32([
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2,
]);
pub const STANDARD_META_ID: &str = "_i";

/// Standard metadata keys the chain recognises in token, series and chain metadata. The fee planner
/// reads the token keys that change a creation's bill (`_brn`, `_ip`, `_soi`, `_srt`) out of the
/// CreateToken call; the builders write `_i` into series metadata and NFT ROMs.
pub mod standard_meta {
    /// The reserved Carbon metadata field for Phantasma IDs.
    pub const ID: &str = "_i";

    pub const CHAIN_ADDRESS: &str = "_a";
    pub const CHAIN_NAME: &str = "_n";
    pub const CHAIN_NEXUS: &str = "_x";
    pub const CHAIN_TOKENOMICS: &str = "_t";

    pub const TOKEN_STAKING_ORG_ID: &str = "_soi";
    pub const TOKEN_STAKING_ORG_THRESHOLD: &str = "_sot";
    pub const TOKEN_STAKING_REWARD_TOKEN: &str = "_srt";
    pub const TOKEN_STAKING_REWARD_PERIOD: &str = "_srp";
    pub const TOKEN_STAKING_REWARD_MUL: &str = "_srm";
    pub const TOKEN_STAKING_REWARD_DIV: &str = "_srd";
    pub const TOKEN_STAKING_LOCK: &str = "_sl";
    pub const TOKEN_STAKING_BOOSTER_TOKEN: &str = "_sbt";
    pub const TOKEN_STAKING_BOOSTER_MUL: &str = "_sbm";
    pub const TOKEN_STAKING_BOOSTER_DIV: &str = "_sbd";
    pub const TOKEN_STAKING_BOOSTER_LIMIT: &str = "_sbl";
    pub const TOKEN_PHANTASMA_SCRIPT: &str = "_phs";
    pub const TOKEN_PHANTASMA_ABI: &str = "_phb";
    pub const TOKEN_PRE_BURN: &str = "_brn";
    pub const TOKEN_INFLATION_PERIOD: &str = "_ip";
    pub const TOKEN_INFLATION_AMOUNTS: &str = "_ia";
    pub const TOKEN_INFLATION_INITIAL_BEGIN: &str = "_iib";
    pub const TOKEN_INFLATION_INITIAL_END: &str = "_iie";
    /// The inflation reset, the Int64 0 or 1. The chain applies it when an update carries it, and
    /// it does not store it.
    pub const TOKEN_INFLATION_FORCE_RESET: &str = "_ifr";
    /// The contract seal. A token whose metadata holds this key with the Int64 1 never gets a VM
    /// contract; see [`crate::TokenMetadataOptions::seal_contract`].
    pub const TOKEN_SEALED_CONTRACT: &str = "_sealed_c";
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SmallString(pub String);

impl SmallString {
    pub fn new(value: impl Into<String>) -> Result<Self> {
        let value = value.into();
        if value.len() > 255 {
            return serialization("SmallString exceeds 255 UTF-8 bytes");
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<&str> for SmallString {
    fn from(value: &str) -> Self {
        Self::new(value).expect("static SmallString fits")
    }
}

impl From<String> for SmallString {
    fn from(value: String) -> Self {
        Self::new(value).expect("SmallString conversion fits")
    }
}

impl fmt::Display for SmallString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl CarbonSerializable for SmallString {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        let raw = self.0.as_bytes();
        writer.write1(raw.len().try_into().map_err(|_| {
            PhantasmaError::Serialization("SmallString exceeds 255 UTF-8 bytes".into())
        })?);
        writer.write(raw);
        Ok(())
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        let len = reader.read1()? as usize;
        let raw = reader.read(len)?;
        String::from_utf8(raw)
            .map(Self)
            .map_err(|err| PhantasmaError::Serialization(err.to_string()))
    }
}

#[derive(Debug, Clone, Default)]
pub struct CarbonWriter {
    buffer: Vec<u8>,
}

impl CarbonWriter {
    pub fn new() -> Self {
        Self { buffer: Vec::new() }
    }

    pub fn write(&mut self, data: impl AsRef<[u8]>) {
        self.buffer.extend_from_slice(data.as_ref());
    }

    pub fn write1(&mut self, value: u8) {
        self.buffer.push(value);
    }

    pub fn write2(&mut self, value: i16) {
        self.write(value.to_le_bytes());
    }

    pub fn write4(&mut self, value: i32) {
        self.write(value.to_le_bytes());
    }

    pub fn write4u(&mut self, value: u32) {
        self.write(value.to_le_bytes());
    }

    pub fn write8(&mut self, value: i64) {
        self.write(value.to_le_bytes());
    }

    pub fn write8u(&mut self, value: u64) {
        self.write(value.to_le_bytes());
    }

    pub fn write16(&mut self, value: Bytes16) {
        self.write(value.0);
    }

    pub fn write32(&mut self, value: Bytes32) {
        self.write(value.0);
    }

    pub fn write64(&mut self, value: Bytes64) {
        self.write(value.0);
    }

    pub fn write_big_int(&mut self, value: &BigInt) -> Result<()> {
        // Carbon BigInt writes a compact header plus the shortest little-endian
        // slice of a 256-bit two's-complement word. The header sign bit carries
        // the fill byte used to reconstruct the full word on read.
        if value.is_zero() {
            self.write1(0);
            return Ok(());
        }

        let word = signed_word_256(value)?;
        let fill = if word[31] & 0x80 != 0 { 0xFF } else { 0x00 };
        let mut len = word.len();
        while len > 0 && word[len - 1] == fill {
            len -= 1;
        }
        let mut header = (len & 0x3F) as u8;
        if fill == 0xFF {
            header |= 0x80;
        }
        self.write1(header);
        self.write(&word[..len]);
        Ok(())
    }

    pub fn write_big_int_array(&mut self, values: &[BigInt]) -> Result<()> {
        self.write4(ensure_u32_len(values.len())? as i32);
        for value in values {
            self.write_big_int(value)?;
        }
        Ok(())
    }

    pub fn write_string_z(&mut self, value: &str) -> Result<()> {
        if value.as_bytes().contains(&0) {
            return serialization("zero-terminated string contains a zero byte");
        }
        self.write(value.as_bytes());
        self.write1(0);
        Ok(())
    }

    pub fn write_string_z_array(&mut self, values: &[String]) -> Result<()> {
        self.write4(ensure_u32_len(values.len())? as i32);
        for value in values {
            self.write_string_z(value)?;
        }
        Ok(())
    }

    pub fn write_byte_array(&mut self, data: impl AsRef<[u8]>) -> Result<()> {
        let raw = data.as_ref();
        self.write4(ensure_u32_len(raw.len())? as i32);
        self.write(raw);
        Ok(())
    }

    pub fn write_byte_arrays(&mut self, values: &[Vec<u8>]) -> Result<()> {
        self.write4(ensure_u32_len(values.len())? as i32);
        for value in values {
            self.write_byte_array(value)?;
        }
        Ok(())
    }

    pub fn write_i8_array(&mut self, values: &[i8]) -> Result<()> {
        self.write4(ensure_u32_len(values.len())? as i32);
        for value in values {
            self.write1(*value as u8);
        }
        Ok(())
    }

    pub fn write_i16_array(&mut self, values: &[i16]) -> Result<()> {
        self.write4(ensure_u32_len(values.len())? as i32);
        for value in values {
            self.write2(*value);
        }
        Ok(())
    }

    pub fn write_i32_array(&mut self, values: &[i32]) -> Result<()> {
        self.write4(ensure_u32_len(values.len())? as i32);
        for value in values {
            self.write4(*value);
        }
        Ok(())
    }

    pub fn write_i64_array(&mut self, values: &[i64]) -> Result<()> {
        self.write4(ensure_u32_len(values.len())? as i32);
        for value in values {
            self.write8(*value);
        }
        Ok(())
    }

    pub fn write_u64_array(&mut self, values: &[u64]) -> Result<()> {
        self.write4(ensure_u32_len(values.len())? as i32);
        for value in values {
            self.write8u(*value);
        }
        Ok(())
    }

    pub fn write_int_array(&mut self, values: &[i128], width: u8, signed: bool) -> Result<()> {
        self.write4(ensure_u32_len(values.len())? as i32);
        for value in values {
            match width {
                1 => {
                    ensure_i128_range(*value, i128::from(i8::MIN), i128::from(u8::MAX), "i8")?;
                    self.write1(*value as u8);
                }
                2 if signed => {
                    ensure_i128_range(*value, i128::from(i16::MIN), i128::from(i16::MAX), "i16")?;
                    self.write2(*value as i16);
                }
                2 => {
                    ensure_i128_range(*value, 0, i128::from(u16::MAX), "u16")?;
                    self.write((*value as u16).to_le_bytes());
                }
                4 if signed => {
                    ensure_i128_range(*value, i128::from(i32::MIN), i128::from(i32::MAX), "i32")?;
                    self.write4(*value as i32);
                }
                4 => {
                    ensure_i128_range(*value, 0, i128::from(u32::MAX), "u32")?;
                    self.write4u(*value as u32);
                }
                8 if signed => {
                    ensure_i128_range(*value, i128::from(i64::MIN), i128::from(i64::MAX), "i64")?;
                    self.write8(*value as i64);
                }
                8 => {
                    ensure_i128_range(*value, 0, i128::from(u64::MAX), "u64")?;
                    self.write8u(*value as u64);
                }
                _ => return serialization(format!("unsupported integer width: {width}")),
            }
        }
        Ok(())
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.buffer
    }

    pub fn bytes(&self) -> &[u8] {
        &self.buffer
    }
}

#[derive(Debug, Clone)]
pub struct CarbonReader<'a> {
    data: &'a [u8],
    offset: usize,
}

impl<'a> CarbonReader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, offset: 0 }
    }

    pub fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.offset)
    }

    pub fn assert_eof(&self) -> Result<()> {
        if self.remaining() != 0 {
            return serialization(format!("unexpected trailing bytes: {}", self.remaining()));
        }
        Ok(())
    }

    pub fn read(&mut self, count: usize) -> Result<Vec<u8>> {
        if count > self.remaining() {
            return serialization("end of stream reached");
        }
        let start = self.offset;
        self.offset += count;
        Ok(self.data[start..start + count].to_vec())
    }

    pub fn read_array<const N: usize>(&mut self) -> Result<[u8; N]> {
        let raw = self.read(N)?;
        Ok(raw.try_into().expect("fixed read length"))
    }

    pub fn read_length(&mut self) -> Result<usize> {
        self.read_length_for(1)
    }

    pub fn read_length_for(&mut self, element_size: usize) -> Result<usize> {
        if element_size == 0 {
            return serialization("invalid array element size");
        }
        let length = self.read4()?;
        if length < 0 {
            return serialization("negative array length");
        }
        let length = length as usize;
        let required = length.checked_mul(element_size).ok_or_else(|| {
            PhantasmaError::Serialization("array length overflows byte count".into())
        })?;
        if required > self.remaining() {
            return serialization(format!(
                "array length {length} exceeds remaining bytes {}",
                self.remaining()
            ));
        }
        Ok(length)
    }

    pub fn read1(&mut self) -> Result<u8> {
        Ok(self.read_array::<1>()?[0])
    }

    pub fn read2(&mut self) -> Result<i16> {
        Ok(i16::from_le_bytes(self.read_array::<2>()?))
    }

    pub fn read4(&mut self) -> Result<i32> {
        Ok(i32::from_le_bytes(self.read_array::<4>()?))
    }

    pub fn read4u(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.read_array::<4>()?))
    }

    pub fn read8(&mut self) -> Result<i64> {
        Ok(i64::from_le_bytes(self.read_array::<8>()?))
    }

    pub fn read8u(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.read_array::<8>()?))
    }

    pub fn read16(&mut self) -> Result<Bytes16> {
        Ok(Bytes16(self.read_array::<16>()?))
    }

    pub fn read32(&mut self) -> Result<Bytes32> {
        Ok(Bytes32(self.read_array::<32>()?))
    }

    pub fn read64(&mut self) -> Result<Bytes64> {
        Ok(Bytes64(self.read_array::<64>()?))
    }

    pub fn read_big_int(&mut self) -> Result<BigInt> {
        let header = self.read1()?;
        self.read_big_int_with_header(header)
    }

    pub fn read_big_int_with_header(&mut self, header: u8) -> Result<BigInt> {
        // Bit 6 is reserved in the current Carbon encoding. Rejecting it keeps
        // readers fail-closed instead of accepting an ambiguous future format.
        if header == 0 {
            return Ok(BigInt::zero());
        }
        let len = (header & 0x3F) as usize;
        if header & 0x40 != 0 || len > 32 {
            return serialization("BigInt too big");
        }
        let fill = if header & 0x80 != 0 { 0xFF } else { 0x00 };
        let mut word = [fill; 32];
        if len > 0 {
            let raw = self.read(len)?;
            word[..len].copy_from_slice(&raw);
        }
        if ((word[31] & 0x80) != 0) != ((header & 0x80) != 0) {
            return serialization("non-standard BigInt header");
        }
        Ok(signed_word_to_big_int(&word))
    }

    pub fn read_big_int_array(&mut self) -> Result<Vec<BigInt>> {
        let count = self.read_length()?;
        (0..count).map(|_| self.read_big_int()).collect()
    }

    pub fn read_string_z(&mut self) -> Result<String> {
        let start = self.offset;
        while self.offset < self.data.len() && self.data[self.offset] != 0 {
            self.offset += 1;
        }
        if self.offset >= self.data.len() {
            return serialization("end of stream reached");
        }
        let raw = self.data[start..self.offset].to_vec();
        self.offset += 1;
        String::from_utf8(raw).map_err(|err| PhantasmaError::Serialization(err.to_string()))
    }

    pub fn read_string_z_array(&mut self) -> Result<Vec<String>> {
        let count = self.read_length()?;
        (0..count).map(|_| self.read_string_z()).collect()
    }

    pub fn read_byte_array(&mut self) -> Result<Vec<u8>> {
        let len = self.read_length()?;
        self.read(len)
    }

    pub fn read_byte_arrays(&mut self) -> Result<Vec<Vec<u8>>> {
        let count = self.read_length_for(4)?;
        (0..count).map(|_| self.read_byte_array()).collect()
    }

    pub fn read_i8_array(&mut self) -> Result<Vec<i8>> {
        let count = self.read_length()?;
        (0..count).map(|_| Ok(self.read1()? as i8)).collect()
    }

    pub fn read_i16_array(&mut self) -> Result<Vec<i16>> {
        let count = self.read_length_for(2)?;
        (0..count).map(|_| self.read2()).collect()
    }

    pub fn read_i32_array(&mut self) -> Result<Vec<i32>> {
        let count = self.read_length_for(4)?;
        (0..count).map(|_| self.read4()).collect()
    }

    pub fn read_i64_array(&mut self) -> Result<Vec<i64>> {
        let count = self.read_length_for(8)?;
        (0..count).map(|_| self.read8()).collect()
    }

    pub fn read_u64_array(&mut self) -> Result<Vec<u64>> {
        let count = self.read_length_for(8)?;
        (0..count).map(|_| self.read8u()).collect()
    }

    pub fn read_int_array(&mut self, width: u8, signed: bool) -> Result<Vec<i128>> {
        let count = self.read_length_for(width as usize)?;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            let value = match width {
                1 if signed => i128::from(self.read1()? as i8),
                1 => i128::from(self.read1()?),
                2 if signed => i128::from(self.read2()?),
                2 => i128::from(u16::from_le_bytes(self.read_array::<2>()?)),
                4 if signed => i128::from(self.read4()?),
                4 => i128::from(self.read4u()?),
                8 if signed => i128::from(self.read8()?),
                8 => i128::from(self.read8u()?),
                _ => return serialization(format!("unsupported integer width: {width}")),
            };
            out.push(value);
        }
        Ok(out)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct IntX(pub BigInt);

impl IntX {
    pub fn new(value: impl Into<BigInt>) -> Self {
        Self(value.into())
    }

    pub fn is_8_byte_safe(&self) -> bool {
        self.0 >= BigInt::from(i64::MIN) && self.0 <= BigInt::from(i64::MAX)
    }

    pub fn as_bigint(&self) -> &BigInt {
        &self.0
    }
}

impl From<i64> for IntX {
    fn from(value: i64) -> Self {
        Self(BigInt::from(value))
    }
}

impl From<u64> for IntX {
    fn from(value: u64) -> Self {
        Self(BigInt::from(value))
    }
}

impl From<i32> for IntX {
    fn from(value: i32) -> Self {
        Self(BigInt::from(value))
    }
}

impl fmt::Display for IntX {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl CarbonSerializable for IntX {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        // IntX keeps the 8-byte fast path used by Carbon configs and call args,
        // then falls back to the generic compact BigInt encoding for wider IDs.
        if self.is_8_byte_safe() {
            let value = self.0.to_i64().expect("checked i64 range");
            writer.write1(if value < 0 { 0x88 } else { 0x08 });
            writer.write8(value);
            return Ok(());
        }
        writer.write_big_int(&self.0)
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        let header = reader.read1()?;
        let len = header & 0x3F;
        if len < 8 {
            return serialization("invalid IntX packing");
        }
        if len == 8 {
            let raw = reader.read_array::<8>()?;
            let value = i64::from_le_bytes(raw);
            let header_negative = header & 0x80 != 0;
            if header_negative == (value < 0) {
                return Ok(Self(BigInt::from(value)));
            }
            let fill = if header_negative { 0xFF } else { 0x00 };
            let mut word = [fill; 32];
            word[..8].copy_from_slice(&raw);
            return Ok(Self(signed_word_to_big_int(&word)));
        }
        Ok(Self(reader.read_big_int_with_header(header)?))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum TxType {
    Call = 0,
    CallMulti = 1,
    Trade = 2,
    TransferFungible = 3,
    TransferFungibleGasPayer = 4,
    TransferNonFungibleSingle = 5,
    TransferNonFungibleSingleGasPayer = 6,
    TransferNonFungibleMulti = 7,
    TransferNonFungibleMultiGasPayer = 8,
    MintFungible = 9,
    BurnFungible = 10,
    BurnFungibleGasPayer = 11,
    MintNonFungible = 12,
    BurnNonFungible = 13,
    BurnNonFungibleGasPayer = 14,
    Phantasma = 15,
    PhantasmaRaw = 16,
}

impl TryFrom<u8> for TxType {
    type Error = PhantasmaError;

    fn try_from(value: u8) -> Result<Self> {
        match value {
            0 => Ok(Self::Call),
            1 => Ok(Self::CallMulti),
            2 => Ok(Self::Trade),
            3 => Ok(Self::TransferFungible),
            4 => Ok(Self::TransferFungibleGasPayer),
            5 => Ok(Self::TransferNonFungibleSingle),
            6 => Ok(Self::TransferNonFungibleSingleGasPayer),
            7 => Ok(Self::TransferNonFungibleMulti),
            8 => Ok(Self::TransferNonFungibleMultiGasPayer),
            9 => Ok(Self::MintFungible),
            10 => Ok(Self::BurnFungible),
            11 => Ok(Self::BurnFungibleGasPayer),
            12 => Ok(Self::MintNonFungible),
            13 => Ok(Self::BurnNonFungible),
            14 => Ok(Self::BurnNonFungibleGasPayer),
            15 => Ok(Self::Phantasma),
            16 => Ok(Self::PhantasmaRaw),
            _ => serialization(format!("unsupported transaction type: {value}")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum ModuleId {
    Governance = 0,
    Token = 1,
    Phantasma = 2,
    Org = 3,
    Market = 4,
    Internal = 0xFFFF_FFFF,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum TokenContractMethod {
    TransferFungible = 0,
    TransferNonFungible = 1,
    CreateToken = 2,
    MintFungible = 3,
    BurnFungible = 4,
    GetBalance = 5,
    CreateTokenSeries = 6,
    DeleteTokenSeries = 7,
    MintNonFungible = 8,
    BurnNonFungible = 9,
    GetInstances = 10,
    GetNonFungibleInfo = 11,
    GetNonFungibleInfoByRomId = 12,
    GetSeriesInfo = 13,
    GetSeriesInfoByMetaId = 14,
    GetTokenInfo = 15,
    GetTokenInfoBySymbol = 16,
    GetTokenSupply = 17,
    GetSeriesSupply = 18,
    GetTokenIdBySymbol = 19,
    GetBalances = 20,
    CreateMintedTokenSeries = 21,
    ApplyInflation = 22,
    UpdateTokenMetadata = 23,
    GetNextTokenInflation = 24,
    SetTokensConfig = 25,
    UpdateSeriesMetadata = 26,
    MintPhantasmaNonFungible = 27,
}

/// Governance module method ids the SDK recognises.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum GovernanceContractMethod {
    /// Registers a name for an address.
    RegisterName = 1,
    /// Replaces the chain's gas configuration.
    SetGasConfig = 3,
}

/// Governance-module arguments for registering a name: the address the name is registered for,
/// then the name.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RegisterNameArgs {
    pub address: Bytes32,
    pub name: SmallString,
}

impl CarbonSerializable for RegisterNameArgs {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        writer.write32(self.address);
        self.name.write_carbon(writer)
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self {
            address: reader.read32()?,
            name: SmallString::read_carbon(reader)?,
        })
    }
}

bitflags! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub struct TokenFlags: u8 {
        const NONE = 0;
        const BIG_FUNGIBLE = 1 << 0;
        const NON_FUNGIBLE = 1 << 1;
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub struct TokensConfigFlags: u8 {
        const NONE = 0;
        const REQUIRE_METADATA = 1 << 0;
        const REQUIRE_SYMBOL = 1 << 1;
        const REQUIRE_NFT_META_ID = 1 << 2;
        const REQUIRE_NFT_STANDARD = 1 << 3;
        const ALLOW_EXPLICIT_NFT_META_ID_MINT = 1 << 4;
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub struct MarketConfigFlags: u32 {
        const NONE = 0;
        const PRICE_REQUIRED = 1 << 0;
        const ENFORCE_ROYALTIES = 1 << 1;
        const CAN_CANCEL_EARLY = 1 << 2;
        const CAN_PURCHASE_LATE = 1 << 3;
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub struct VMStructFlags: u8 {
        const NONE = 0;
        const DYNAMIC_EXTRAS = 1 << 0;
        const IS_SORTED = 1 << 1;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ListingType {
    FixedPrice = 0,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum MarketContractMethod {
    SellToken = 0,
    SellTokenById = 1,
    CancelSale = 2,
    CancelSaleById = 3,
    BuyToken = 4,
    BuyTokenById = 5,
    GetTokenListingCount = 6,
    GetTokenListingInfo = 7,
    GetTokenListingInfoById = 8,
}

pub const MARKET_MINIMUM_LISTING_TIME_MS: u64 = 1_000;
pub const MARKET_MAXIMUM_LISTING_TIME_MS: u64 = 1_000 * 60 * 60 * 24 * 90;
pub const MARKET_DELISTING_GRACE_MS: u64 = 1_000 * 60 * 60 * 24;
pub const MARKET_ROYALTY_ONE_PERCENT: u64 = 10_000_000;
pub const MARKET_ROYALTY_HUNDRED_PERCENT: u64 = 100 * MARKET_ROYALTY_ONE_PERCENT;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VMType {
    Dynamic,
    Array,
    Bytes,
    Struct,
    Int8,
    Int16,
    Int32,
    Int64,
    Int256,
    Bytes16,
    Bytes32,
    Bytes64,
    String,
    ArrayDynamic,
    ArrayBytes,
    ArrayStruct,
    ArrayInt8,
    ArrayInt16,
    ArrayInt32,
    ArrayInt64,
    ArrayInt256,
    ArrayBytes16,
    ArrayBytes32,
    ArrayBytes64,
    ArrayString,
}

impl VMType {
    pub fn code(self) -> u8 {
        match self {
            Self::Dynamic => 0,
            Self::Array | Self::ArrayDynamic => 1,
            Self::Bytes => 2,
            Self::Struct => 4,
            Self::Int8 => 6,
            Self::Int16 => 8,
            Self::Int32 => 10,
            Self::Int64 => 12,
            Self::Int256 => 14,
            Self::Bytes16 => 16,
            Self::Bytes32 => 18,
            Self::Bytes64 => 20,
            Self::String => 22,
            Self::ArrayBytes => 3,
            Self::ArrayStruct => 5,
            Self::ArrayInt8 => 7,
            Self::ArrayInt16 => 9,
            Self::ArrayInt32 => 11,
            Self::ArrayInt64 => 13,
            Self::ArrayInt256 => 15,
            Self::ArrayBytes16 => 17,
            Self::ArrayBytes32 => 19,
            Self::ArrayBytes64 => 21,
            Self::ArrayString => 23,
        }
    }
}

impl TryFrom<u8> for VMType {
    type Error = PhantasmaError;

    fn try_from(value: u8) -> Result<Self> {
        match value {
            0 => Ok(Self::Dynamic),
            1 => Ok(Self::ArrayDynamic),
            2 => Ok(Self::Bytes),
            4 => Ok(Self::Struct),
            6 => Ok(Self::Int8),
            8 => Ok(Self::Int16),
            10 => Ok(Self::Int32),
            12 => Ok(Self::Int64),
            14 => Ok(Self::Int256),
            16 => Ok(Self::Bytes16),
            18 => Ok(Self::Bytes32),
            20 => Ok(Self::Bytes64),
            22 => Ok(Self::String),
            3 => Ok(Self::ArrayBytes),
            5 => Ok(Self::ArrayStruct),
            7 => Ok(Self::ArrayInt8),
            9 => Ok(Self::ArrayInt16),
            11 => Ok(Self::ArrayInt32),
            13 => Ok(Self::ArrayInt64),
            15 => Ok(Self::ArrayInt256),
            17 => Ok(Self::ArrayBytes16),
            19 => Ok(Self::ArrayBytes32),
            21 => Ok(Self::ArrayBytes64),
            23 => Ok(Self::ArrayString),
            _ => serialization(format!("unsupported VM dynamic type: {value}")),
        }
    }
}

pub fn bytes32_from_public_key(public_key: &[u8]) -> Result<Bytes32> {
    if public_key.len() != 32 {
        return crypto(format!(
            "public key length must be 32, got {}",
            public_key.len()
        ));
    }
    Bytes32::try_from_slice(public_key)
}

pub fn bytes32_from_phantasma_address(address: &Address) -> Result<Bytes32> {
    if !matches!(address.kind(), AddressKind::User | AddressKind::System) {
        return crypto(format!("unsupported address kind {:?}", address.kind()));
    }
    Bytes32::try_from_slice(&address.data()[2..])
}

pub fn bytes32_from_phantasma_address_text(text: &str) -> Result<Bytes32> {
    bytes32_from_phantasma_address(&Address::from_text(text)?)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VMVariableSchema {
    pub vm_type: VMType,
    pub struct_def: Option<VMStructSchema>,
}

impl VMVariableSchema {
    pub fn new(vm_type: VMType) -> Self {
        Self {
            vm_type,
            struct_def: None,
        }
    }

    pub fn with_struct(vm_type: VMType, struct_def: VMStructSchema) -> Self {
        Self {
            vm_type,
            struct_def: Some(struct_def),
        }
    }
}

impl CarbonSerializable for VMVariableSchema {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        writer.write1(self.vm_type.code());
        if matches!(self.vm_type, VMType::Struct | VMType::ArrayStruct) {
            self.struct_def
                .clone()
                .unwrap_or_default()
                .write_carbon(writer)?;
        }
        Ok(())
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        let vm_type = VMType::try_from(reader.read1()?)?;
        let struct_def = if matches!(vm_type, VMType::Struct | VMType::ArrayStruct) {
            let struct_def = VMStructSchema::read_carbon(reader)?;
            // The struct schema of a Struct or Array_Struct type must have at least one field, as the
            // chain requires. A struct read by a struct schema without fields and without
            // DynamicExtras takes no input bytes. An Array_Struct of such structs could then ask for
            // memory for many structs, and its input would hold only their count. A struct schema
            // with DynamicExtras and no fields is refused too.
            if struct_def.fields.is_empty() {
                return serialization(format!(
                    "{} needs at least one field in its struct schema",
                    vm_type_name(vm_type)?
                ));
            }
            Some(struct_def)
        } else {
            None
        };
        Ok(Self {
            vm_type,
            struct_def,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VMNamedVariableSchema {
    pub name: SmallString,
    pub schema: VMVariableSchema,
}

impl VMNamedVariableSchema {
    pub fn new(name: impl Into<SmallString>, vm_type: VMType) -> Self {
        Self {
            name: name.into(),
            schema: VMVariableSchema::new(vm_type),
        }
    }

    pub fn make(name: impl Into<SmallString>, vm_type: VMType) -> Self {
        Self::new(name, vm_type)
    }

    pub fn with_struct(
        name: impl Into<SmallString>,
        vm_type: VMType,
        struct_def: VMStructSchema,
    ) -> Self {
        Self {
            name: name.into(),
            schema: VMVariableSchema::with_struct(vm_type, struct_def),
        }
    }

    pub fn make_with_struct(
        name: impl Into<SmallString>,
        vm_type: VMType,
        struct_def: VMStructSchema,
    ) -> Self {
        Self::with_struct(name, vm_type, struct_def)
    }
}

impl CarbonSerializable for VMNamedVariableSchema {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        self.name.write_carbon(writer)?;
        self.schema.write_carbon(writer)
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self {
            name: SmallString::read_carbon(reader)?,
            schema: VMVariableSchema::read_carbon(reader)?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VMStructSchema {
    pub fields: Vec<VMNamedVariableSchema>,
    pub flags: VMStructFlags,
}

impl VMStructSchema {
    pub fn new(fields: Vec<VMNamedVariableSchema>) -> Self {
        Self {
            fields,
            flags: VMStructFlags::NONE,
        }
    }

    pub fn with_flags(fields: Vec<VMNamedVariableSchema>, flags: VMStructFlags) -> Self {
        Self { fields, flags }
    }
}

impl CarbonSerializable for VMStructSchema {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        writer.write4(ensure_u32_len(self.fields.len())? as i32);
        for item in &self.fields {
            item.write_carbon(writer)?;
        }
        writer.write1(self.flags.bits());
        Ok(())
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        let count = reader.read_length()?;
        let mut fields = Vec::with_capacity(count);
        for _ in 0..count {
            fields.push(VMNamedVariableSchema::read_carbon(reader)?);
        }
        Ok(Self {
            fields,
            flags: VMStructFlags::from_bits_retain(reader.read1()?),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VMValue {
    None,
    Dynamic(Box<VMDynamicVariable>),
    Bytes(Vec<u8>),
    Struct(VMDynamicStruct),
    Int(i64),
    Int256(BigInt),
    Bytes16(Bytes16),
    Bytes32(Bytes32),
    Bytes64(Bytes64),
    String(String),
    ArrayDynamic(Vec<VMDynamicVariable>),
    ArrayBytes(Vec<Vec<u8>>),
    ArrayStruct(VMStructArray),
    ArrayInt8(Vec<i8>),
    ArrayInt16(Vec<i16>),
    ArrayInt32(Vec<i32>),
    ArrayInt64(Vec<i64>),
    ArrayInt256(Vec<BigInt>),
    ArrayBytes16(Vec<Bytes16>),
    ArrayBytes32(Vec<Bytes32>),
    ArrayBytes64(Vec<Bytes64>),
    ArrayString(Vec<String>),
    /// A typed value for a Dynamic field, for the metadata builders. They convert it and write it
    /// as a `Dynamic` value. The reader never returns it, and the writer refuses it.
    MetadataDynamic(Box<MetadataDynamicValue>),
    /// Typed values for an Array_Dynamic field, for the metadata builders. They convert them and
    /// write them as an `ArrayDynamic` value. The reader never returns them, and the writer refuses
    /// them.
    ArrayMetadataDynamic(Vec<MetadataDynamicValue>),
}

/// The value of a Dynamic metadata field, or of one item of an Array_Dynamic field. Such a field
/// can hold a value of any VM type, and the chain stores the type with the value, so the type is
/// named here. The metadata builders take it as [`VMValue::MetadataDynamic`] or, for an
/// Array_Dynamic field, as [`VMValue::ArrayMetadataDynamic`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetadataDynamicValue {
    /// The type the chain stores with the value. It cannot be Dynamic, Array_Dynamic, Struct or
    /// Array_Struct.
    pub vm_type: VMType,
    /// The value, given as for a metadata field of `vm_type`.
    pub value: VMValue,
}

impl MetadataDynamicValue {
    pub fn new(vm_type: VMType, value: VMValue) -> Self {
        Self { vm_type, value }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VMDynamicVariable {
    pub vm_type: VMType,
    pub data: VMValue,
}

impl VMDynamicVariable {
    pub fn new(vm_type: VMType, data: VMValue) -> Self {
        Self { vm_type, data }
    }

    pub fn string(value: impl Into<String>) -> Self {
        Self::new(VMType::String, VMValue::String(value.into()))
    }

    pub fn int32(value: i32) -> Self {
        Self::new(VMType::Int32, VMValue::Int(i64::from(value)))
    }

    pub fn int64(value: i64) -> Self {
        Self::new(VMType::Int64, VMValue::Int(value))
    }

    pub fn int256(value: impl Into<BigInt>) -> Self {
        Self::new(VMType::Int256, VMValue::Int256(value.into()))
    }

    pub fn bytes(value: impl Into<Vec<u8>>) -> Self {
        Self::new(VMType::Bytes, VMValue::Bytes(value.into()))
    }

    pub fn write_static(
        &self,
        vm_type: VMType,
        schema: Option<&VMStructSchema>,
        writer: &mut CarbonWriter,
    ) -> Result<bool> {
        // Data that does not match the type is written below as an empty or zero value of the type.
        // A typed metadata value written that way would lose its value. In an Array_Dynamic field
        // it would be an empty Array_Dynamic, which a token metadata update reads as the removal of
        // the field. So it is refused here.
        if matches!(
            self.data,
            VMValue::MetadataDynamic(_) | VMValue::ArrayMetadataDynamic(_)
        ) {
            return serialization(
                "a MetadataDynamicValue is converted by the metadata builders and cannot be written as it is",
            );
        }
        // If the value has another type, the default value of the schema type is written in its
        // place. So the bytes still hold one value for each field of the schema. The function
        // returns Ok(false), as the chain's writer does.
        if self.vm_type != vm_type {
            default_dynamic_variable(vm_type).write_static(vm_type, schema, writer)?;
            return Ok(false);
        }
        // Data of another form than the type is written below as an empty or zero value of the
        // type, and the function returns Ok(false). In an Array_Dynamic field of a token metadata
        // update such a value removes the field.
        let holds_its_form = self.holds_data_of(vm_type);
        match vm_type {
            VMType::Dynamic => {
                let inner = match &self.data {
                    VMValue::Dynamic(value) => value.as_ref().clone(),
                    _ => VMDynamicVariable::new(
                        VMType::ArrayDynamic,
                        VMValue::ArrayDynamic(Vec::new()),
                    ),
                };
                inner.write_carbon(writer)?;
            }
            VMType::Bytes => writer.write_byte_array(match &self.data {
                VMValue::Bytes(value) => value.as_slice(),
                _ => &[],
            })?,
            VMType::Struct => {
                // If the value holds no struct, an empty struct is written, and the function
                // returns Ok(false).
                let is_struct = matches!(self.data, VMValue::Struct(_));
                let structure = match &self.data {
                    VMValue::Struct(value) => value.clone(),
                    _ => VMDynamicStruct::default(),
                };
                let written = match schema {
                    Some(schema) => structure.write_with_schema(schema, writer)?,
                    None => {
                        structure.write_carbon(writer)?;
                        true
                    }
                };
                return Ok(written && is_struct);
            }
            VMType::Int8 => writer.write1(self.as_i64() as i8 as u8),
            VMType::Int16 => writer.write2(self.as_i64() as i16),
            VMType::Int32 => writer.write4(self.as_i64() as i32),
            VMType::Int64 => writer.write8(self.as_i64()),
            VMType::Int256 => writer.write_big_int(&self.as_bigint())?,
            VMType::Bytes16 => writer.write16(match &self.data {
                VMValue::Bytes16(value) => *value,
                _ => EMPTY_BYTES16,
            }),
            VMType::Bytes32 => writer.write32(match &self.data {
                VMValue::Bytes32(value) => *value,
                _ => EMPTY_BYTES32,
            }),
            VMType::Bytes64 => writer.write64(match &self.data {
                VMValue::Bytes64(value) => *value,
                _ => EMPTY_BYTES64,
            }),
            VMType::String => writer.write_string_z(match &self.data {
                VMValue::String(value) => value,
                _ => "",
            })?,
            VMType::ArrayDynamic => match &self.data {
                VMValue::ArrayDynamic(values) => write_dynamic_variables(writer, values)?,
                _ => write_dynamic_variables(writer, &[])?,
            },
            VMType::ArrayBytes => {
                if let VMValue::ArrayBytes(values) = &self.data {
                    writer.write_byte_arrays(values)?;
                } else {
                    writer.write_byte_arrays(&[])?;
                }
            }
            VMType::ArrayStruct => {
                // If the value holds no array of structs, an empty array is written, and the
                // function returns Ok(false).
                let is_array = matches!(self.data, VMValue::ArrayStruct(_));
                let array = match &self.data {
                    VMValue::ArrayStruct(value) => value.clone(),
                    _ => VMStructArray::default(),
                };
                writer.write4(ensure_u32_len(array.structs.len())? as i32);
                // When no schema is given, the struct schema of the value is written right after
                // the count. It is written even if it has no fields and even for an empty array, as
                // the chain writes it. If that schema has fields, the structs are written by it.
                // Otherwise each struct is written with its own field names and types.
                let used_schema = match schema {
                    Some(schema) => Some(schema),
                    None => {
                        array.schema.write_carbon(writer)?;
                        if array.schema.fields.is_empty() {
                            None
                        } else {
                            Some(&array.schema)
                        }
                    }
                };
                let mut written = is_array;
                for item in &array.structs {
                    if let Some(schema) = used_schema {
                        written = item.write_with_schema(schema, writer)? && written;
                    } else {
                        item.write_carbon(writer)?;
                    }
                }
                return Ok(written);
            }
            VMType::ArrayInt8 => {
                if let VMValue::ArrayInt8(values) = &self.data {
                    writer.write_i8_array(values)?;
                } else {
                    writer.write_i8_array(&[])?;
                }
            }
            VMType::ArrayInt16 => {
                if let VMValue::ArrayInt16(values) = &self.data {
                    writer.write_i16_array(values)?;
                } else {
                    writer.write_i16_array(&[])?;
                }
            }
            VMType::ArrayInt32 => {
                if let VMValue::ArrayInt32(values) = &self.data {
                    writer.write_i32_array(values)?;
                } else {
                    writer.write_i32_array(&[])?;
                }
            }
            VMType::ArrayInt64 => {
                if let VMValue::ArrayInt64(values) = &self.data {
                    writer.write_i64_array(values)?;
                } else {
                    writer.write_i64_array(&[])?;
                }
            }
            VMType::ArrayInt256 => {
                if let VMValue::ArrayInt256(values) = &self.data {
                    writer.write_big_int_array(values)?;
                } else {
                    writer.write_big_int_array(&[])?;
                }
            }
            VMType::ArrayBytes16 => {
                let values = match &self.data {
                    VMValue::ArrayBytes16(values) => values.as_slice(),
                    _ => &[],
                };
                writer.write4(ensure_u32_len(values.len())? as i32);
                for value in values {
                    writer.write16(*value);
                }
            }
            VMType::ArrayBytes32 => {
                let values = match &self.data {
                    VMValue::ArrayBytes32(values) => values.as_slice(),
                    _ => &[],
                };
                writer.write4(ensure_u32_len(values.len())? as i32);
                for value in values {
                    writer.write32(*value);
                }
            }
            VMType::ArrayBytes64 => {
                let values = match &self.data {
                    VMValue::ArrayBytes64(values) => values.as_slice(),
                    _ => &[],
                };
                writer.write4(ensure_u32_len(values.len())? as i32);
                for value in values {
                    writer.write64(*value);
                }
            }
            VMType::ArrayString => {
                if let VMValue::ArrayString(values) = &self.data {
                    writer.write_string_z_array(values)?;
                } else {
                    writer.write_string_z_array(&[])?;
                }
            }
            VMType::Array => return serialization("unsupported VM dynamic type: Array"),
        }
        Ok(holds_its_form)
    }

    /// Returns true if the data has the form a value of `vm_type` is written from. A Dynamic value
    /// holds a value or nothing, and nothing is written as the empty Array_Dynamic the chain reads
    /// as no value.
    fn holds_data_of(&self, vm_type: VMType) -> bool {
        matches!(
            (vm_type, &self.data),
            (VMType::Dynamic, VMValue::Dynamic(_) | VMValue::None)
                | (VMType::Bytes, VMValue::Bytes(_))
                | (VMType::Struct, VMValue::Struct(_))
                | (
                    VMType::Int8 | VMType::Int16 | VMType::Int32 | VMType::Int64 | VMType::Int256,
                    VMValue::Int(_) | VMValue::Int256(_)
                )
                | (VMType::Bytes16, VMValue::Bytes16(_))
                | (VMType::Bytes32, VMValue::Bytes32(_))
                | (VMType::Bytes64, VMValue::Bytes64(_))
                | (VMType::String, VMValue::String(_))
                | (VMType::ArrayDynamic, VMValue::ArrayDynamic(_))
                | (VMType::ArrayBytes, VMValue::ArrayBytes(_))
                | (VMType::ArrayStruct, VMValue::ArrayStruct(_))
                | (VMType::ArrayInt8, VMValue::ArrayInt8(_))
                | (VMType::ArrayInt16, VMValue::ArrayInt16(_))
                | (VMType::ArrayInt32, VMValue::ArrayInt32(_))
                | (VMType::ArrayInt64, VMValue::ArrayInt64(_))
                | (VMType::ArrayInt256, VMValue::ArrayInt256(_))
                | (VMType::ArrayBytes16, VMValue::ArrayBytes16(_))
                | (VMType::ArrayBytes32, VMValue::ArrayBytes32(_))
                | (VMType::ArrayBytes64, VMValue::ArrayBytes64(_))
                | (VMType::ArrayString, VMValue::ArrayString(_))
        )
    }

    pub fn read_static(
        vm_type: VMType,
        schema: Option<&VMStructSchema>,
        reader: &mut CarbonReader<'_>,
    ) -> Result<VMValue> {
        Ok(match vm_type {
            VMType::Dynamic => VMValue::Dynamic(Box::new(Self::read_carbon(reader)?)),
            VMType::Bytes => VMValue::Bytes(reader.read_byte_array()?),
            VMType::Struct => VMValue::Struct(match schema {
                Some(schema) => VMDynamicStruct::read_with_schema(schema, reader)?,
                None => VMDynamicStruct::read_carbon(reader)?,
            }),
            VMType::Int8 => VMValue::Int(reader.read1()? as i8 as i64),
            VMType::Int16 => VMValue::Int(i64::from(reader.read2()?)),
            VMType::Int32 => VMValue::Int(i64::from(reader.read4()?)),
            VMType::Int64 => VMValue::Int(reader.read8()?),
            VMType::Int256 => VMValue::Int256(reader.read_big_int()?),
            VMType::Bytes16 => VMValue::Bytes16(reader.read16()?),
            VMType::Bytes32 => VMValue::Bytes32(reader.read32()?),
            VMType::Bytes64 => VMValue::Bytes64(reader.read64()?),
            VMType::String => VMValue::String(reader.read_string_z()?),
            VMType::ArrayDynamic => VMValue::ArrayDynamic(read_dynamic_variables(reader)?),
            VMType::ArrayBytes => VMValue::ArrayBytes(reader.read_byte_arrays()?),
            VMType::ArrayStruct => {
                let count = reader.read_length()?;
                // When no schema is given, the bytes hold the struct schema right after the count,
                // even for an empty array. The chain writes it the same way. If that schema has
                // fields, the structs are read by it. Otherwise each struct is read with its own
                // field names and types.
                let array_schema = match schema {
                    Some(schema) => schema.clone(),
                    None => VMStructSchema::read_carbon(reader)?,
                };
                let used_schema = if schema.is_some() || !array_schema.fields.is_empty() {
                    Some(&array_schema)
                } else {
                    None
                };
                let mut structs = Vec::with_capacity(count);
                for _ in 0..count {
                    structs.push(match used_schema {
                        Some(schema) => VMDynamicStruct::read_with_schema(schema, reader)?,
                        None => VMDynamicStruct::read_carbon(reader)?,
                    });
                }
                VMValue::ArrayStruct(VMStructArray {
                    schema: array_schema,
                    structs,
                })
            }
            VMType::ArrayInt8 => VMValue::ArrayInt8(reader.read_i8_array()?),
            VMType::ArrayInt16 => VMValue::ArrayInt16(reader.read_i16_array()?),
            VMType::ArrayInt32 => VMValue::ArrayInt32(reader.read_i32_array()?),
            VMType::ArrayInt64 => VMValue::ArrayInt64(reader.read_i64_array()?),
            VMType::ArrayInt256 => VMValue::ArrayInt256(reader.read_big_int_array()?),
            VMType::ArrayBytes16 => {
                let count = reader.read_length_for(16)?;
                let mut out = Vec::with_capacity(count);
                for _ in 0..count {
                    out.push(reader.read16()?);
                }
                VMValue::ArrayBytes16(out)
            }
            VMType::ArrayBytes32 => {
                let count = reader.read_length_for(32)?;
                let mut out = Vec::with_capacity(count);
                for _ in 0..count {
                    out.push(reader.read32()?);
                }
                VMValue::ArrayBytes32(out)
            }
            VMType::ArrayBytes64 => {
                let count = reader.read_length_for(64)?;
                let mut out = Vec::with_capacity(count);
                for _ in 0..count {
                    out.push(reader.read64()?);
                }
                VMValue::ArrayBytes64(out)
            }
            VMType::ArrayString => VMValue::ArrayString(reader.read_string_z_array()?),
            VMType::Array => return serialization("unsupported VM dynamic type: Array"),
        })
    }

    fn as_i64(&self) -> i64 {
        match &self.data {
            VMValue::Int(value) => *value,
            VMValue::Int256(value) => value.to_i64().unwrap_or(0),
            _ => 0,
        }
    }

    fn as_bigint(&self) -> BigInt {
        match &self.data {
            VMValue::Int(value) => BigInt::from(*value),
            VMValue::Int256(value) => value.clone(),
            _ => BigInt::zero(),
        }
    }
}

impl CarbonSerializable for VMDynamicVariable {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        writer.write1(self.vm_type.code());
        // A value written with its type has no schema to report a mismatch to. Written as it is,
        // data that does not fit the type would be an empty or zero value of the type, and in an
        // Array_Dynamic field of a token metadata update that removes the field. So it is refused.
        if !self.write_static(self.vm_type, None, writer)? {
            return serialization(format!(
                "a value of type {} holds data of another form",
                vm_type_name(self.vm_type)?
            ));
        }
        Ok(())
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        let vm_type = VMType::try_from(reader.read1()?)?;
        let data = Self::read_static(vm_type, None, reader)?;
        Ok(Self { vm_type, data })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VMNamedDynamicVariable {
    pub name: SmallString,
    pub value: VMDynamicVariable,
}

impl VMNamedDynamicVariable {
    pub fn new(name: impl Into<SmallString>, value: VMDynamicVariable) -> Self {
        Self {
            name: name.into(),
            value,
        }
    }

    pub fn make(name: impl Into<SmallString>, vm_type: VMType, value: VMValue) -> Self {
        Self::new(name, VMDynamicVariable::new(vm_type, value))
    }
}

impl CarbonSerializable for VMNamedDynamicVariable {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        self.name.write_carbon(writer)?;
        self.value.write_carbon(writer)
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self {
            name: SmallString::read_carbon(reader)?,
            value: VMDynamicVariable::read_carbon(reader)?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VMDynamicStruct {
    pub fields: Vec<VMNamedDynamicVariable>,
}

impl VMDynamicStruct {
    pub fn new(fields: Vec<VMNamedDynamicVariable>) -> Self {
        let mut out = Self { fields };
        out.sort();
        out
    }

    pub fn sort(&mut self) {
        self.fields
            .sort_by(|left, right| left.name.0.cmp(&right.name.0));
    }

    pub fn get(&self, name: &str) -> Option<&VMDynamicVariable> {
        self.fields
            .iter()
            .find(|field| field.name.0 == name)
            .map(|field| &field.value)
    }

    pub fn write_with_schema(
        &self,
        schema: &VMStructSchema,
        writer: &mut CarbonWriter,
    ) -> Result<bool> {
        let mut ok = true;
        let mut found = 0usize;
        for schema_field in &schema.fields {
            let Some(field) = self.get(&schema_field.name.0) else {
                // A missing field is written as the default value of its type. So the bytes
                // still hold one value for each field of the schema. The function returns
                // Ok(false), as the chain's writer does.
                default_dynamic_variable(schema_field.schema.vm_type).write_static(
                    schema_field.schema.vm_type,
                    schema_field.schema.struct_def.as_ref(),
                    writer,
                )?;
                ok = false;
                continue;
            };
            found += 1;
            ok = field.write_static(
                schema_field.schema.vm_type,
                schema_field.schema.struct_def.as_ref(),
                writer,
            )? && ok;
        }

        if !schema.flags.contains(VMStructFlags::DYNAMIC_EXTRAS) {
            return Ok(ok);
        }

        let extras: Vec<_> = self
            .fields
            .iter()
            .filter(|field| {
                !schema
                    .fields
                    .iter()
                    .any(|schema_field| schema_field.name == field.name)
            })
            .cloned()
            .collect();
        if found == schema.fields.len() && extras.is_empty() {
            writer.write4u(0);
            return Ok(ok);
        }
        write_named_dynamic_variables(writer, &extras)?;
        Ok(ok)
    }

    pub fn read_with_schema(
        schema: &VMStructSchema,
        reader: &mut CarbonReader<'_>,
    ) -> Result<Self> {
        let mut fields = Vec::new();
        for schema_field in &schema.fields {
            let data = VMDynamicVariable::read_static(
                schema_field.schema.vm_type,
                schema_field.schema.struct_def.as_ref(),
                reader,
            )?;
            fields.push(VMNamedDynamicVariable {
                name: schema_field.name.clone(),
                value: VMDynamicVariable {
                    vm_type: schema_field.schema.vm_type,
                    data,
                },
            });
        }
        if schema.flags.contains(VMStructFlags::DYNAMIC_EXTRAS) {
            fields.extend(read_named_dynamic_variables(reader)?);
        }
        Ok(Self::new(fields))
    }
}

impl CarbonSerializable for VMDynamicStruct {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        let mut cloned = self.clone();
        cloned.sort();
        write_named_dynamic_variables(writer, &cloned.fields)
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self::new(read_named_dynamic_variables(reader)?))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VMStructArray {
    pub schema: VMStructSchema,
    pub structs: Vec<VMDynamicStruct>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TokenSchemas {
    pub series_metadata: VMStructSchema,
    pub rom: VMStructSchema,
    pub ram: VMStructSchema,
}

impl CarbonSerializable for TokenSchemas {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        self.series_metadata.write_carbon(writer)?;
        self.rom.write_carbon(writer)?;
        self.ram.write_carbon(writer)
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self {
            series_metadata: VMStructSchema::read_carbon(reader)?,
            rom: VMStructSchema::read_carbon(reader)?,
            ram: VMStructSchema::read_carbon(reader)?,
        })
    }
}

/// A field of a token schema as [`parse_token_schemas_json`] reads it: its name, its VM type and,
/// for a Struct or Array_Struct field, the fields of its struct.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenSchemaField {
    pub name: String,
    pub vm_type: VMType,
    /// The fields of a Struct field, or of each struct of an Array_Struct field. Empty for the
    /// other types.
    pub fields: Vec<TokenSchemaField>,
}

impl TokenSchemaField {
    pub fn new(name: impl Into<String>, vm_type: VMType) -> Self {
        Self::with_fields(name, vm_type, Vec::new())
    }

    /// Returns a Struct or Array_Struct field with the fields of its struct.
    pub fn with_fields(
        name: impl Into<String>,
        vm_type: VMType,
        fields: Vec<TokenSchemaField>,
    ) -> Self {
        Self {
            name: name.into(),
            vm_type,
            fields,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TokenSchemasJson {
    pub series_metadata: Vec<TokenSchemaField>,
    pub rom: Vec<TokenSchemaField>,
    pub ram: Vec<TokenSchemaField>,
}

#[allow(clippy::upper_case_acronyms)]
pub type TokenSchemasJSON = TokenSchemasJson;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ChainConfig {
    pub version: u8,
    pub reserved1: u8,
    pub reserved2: u8,
    pub reserved3: u8,
    pub allowed_tx_types: u32,
    pub expiry_window: u32,
    pub block_rate_target: u32,
}

impl CarbonSerializable for ChainConfig {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        writer.write1(self.version);
        writer.write1(self.reserved1);
        writer.write1(self.reserved2);
        writer.write1(self.reserved3);
        writer.write4u(self.allowed_tx_types);
        writer.write4u(self.expiry_window);
        writer.write4u(self.block_rate_target);
        Ok(())
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self {
            version: reader.read1()?,
            reserved1: reader.read1()?,
            reserved2: reader.read1()?,
            reserved3: reader.read1()?,
            allowed_tx_types: reader.read4u()?,
            expiry_window: reader.read4u()?,
            block_rate_target: reader.read4u()?,
        })
    }
}

/// On-chain gas configuration (governance module).
///
/// The gas-model-v2 extension fields serialize only for `version >= 1`, mirroring the chain's
/// wire format exactly: the version-0 byte image is frozen forever for historical replay, and a
/// version>=1 image truncated to the v0 length fails to parse (the tail read errors on end of
/// stream).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GasConfig {
    pub version: u8,
    pub max_name_length: u8,
    pub max_token_symbol_length: u8,
    pub fee_shift: u8,
    pub max_structure_size: u32,
    pub fee_multiplier: u64,
    pub gas_token_id: u64,
    pub data_token_id: u64,
    pub minimum_gas_offer: u64,
    pub data_escrow_per_row: u64,
    pub gas_fee_transfer: u64,
    pub gas_fee_query: u64,
    pub gas_fee_create_token_base: u64,
    pub gas_fee_create_token_symbol: u64,
    pub gas_fee_create_token_series: u64,
    pub gas_fee_per_byte: u64,
    pub gas_fee_register_name: u64,
    pub gas_burn_ratio_mul: u64,
    pub gas_burn_ratio_shift: u8,
    // Gas-model-v2 extension (version >= 1 only).
    /// Floor applied to every settled gas bill (kcal-base). 0 = no floor (v1-equivalent).
    pub minimum_gas_bill: u64,
    /// Producer fee-split ratio; same mul/shift fixed-point form as the burn ratio.
    pub gas_producer_ratio_mul: u64,
    pub gas_producer_ratio_shift: u8,
    /// Dapp (tx gasTarget) fee-split ratio.
    pub gas_dapp_ratio_mul: u64,
    pub gas_dapp_ratio_shift: u8,
    /// Product-decision prices ("policy fees") in kcal-base, charged directly with no fee
    /// multiplier stage. Under v2 they replace the unit-priced gas_fee_create_token_* and
    /// gas_fee_register_name fields, which stay serialized for version-0 replay.
    pub policy_fee_create_token_base: u64,
    /// Halved per symbol char after the first (v1 rule kept).
    pub policy_fee_create_token_symbol: u64,
    pub policy_fee_create_token_series: u64,
    /// Shifted right by (name length - 1) like the v1 field (v1 rule kept).
    pub policy_fee_register_name: u64,
    /// The frozen pre-flip data_escrow_per_row: storage rows existing before the v2 flip
    /// refund at this price (exactly what they escrowed under v1). Immutable after the flip.
    pub legacy_data_escrow_per_row: u64,
}

impl GasConfig {
    /// True when this config activates the gas-model-v2 billing rules (config version >= 1).
    /// The gas model is gated by the config version, not by a chain feature level.
    pub fn has_gas_model_v2(&self) -> bool {
        self.version >= 1
    }
}

impl CarbonSerializable for GasConfig {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        writer.write1(self.version);
        writer.write1(self.max_name_length);
        writer.write1(self.max_token_symbol_length);
        writer.write1(self.fee_shift);
        writer.write4u(self.max_structure_size);
        writer.write8u(self.fee_multiplier);
        writer.write8u(self.gas_token_id);
        writer.write8u(self.data_token_id);
        writer.write8u(self.minimum_gas_offer);
        writer.write8u(self.data_escrow_per_row);
        writer.write8u(self.gas_fee_transfer);
        writer.write8u(self.gas_fee_query);
        writer.write8u(self.gas_fee_create_token_base);
        writer.write8u(self.gas_fee_create_token_symbol);
        writer.write8u(self.gas_fee_create_token_series);
        writer.write8u(self.gas_fee_per_byte);
        writer.write8u(self.gas_fee_register_name);
        writer.write8u(self.gas_burn_ratio_mul);
        writer.write1(self.gas_burn_ratio_shift);
        if self.version == 0 {
            // Version-0 wire image must stay byte-identical to the pre-v2 layout.
            return Ok(());
        }
        writer.write8u(self.minimum_gas_bill);
        writer.write8u(self.gas_producer_ratio_mul);
        writer.write1(self.gas_producer_ratio_shift);
        writer.write8u(self.gas_dapp_ratio_mul);
        writer.write1(self.gas_dapp_ratio_shift);
        writer.write8u(self.policy_fee_create_token_base);
        writer.write8u(self.policy_fee_create_token_symbol);
        writer.write8u(self.policy_fee_create_token_series);
        writer.write8u(self.policy_fee_register_name);
        writer.write8u(self.legacy_data_escrow_per_row);
        Ok(())
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        let mut config = Self {
            version: reader.read1()?,
            max_name_length: reader.read1()?,
            max_token_symbol_length: reader.read1()?,
            fee_shift: reader.read1()?,
            max_structure_size: reader.read4u()?,
            fee_multiplier: reader.read8u()?,
            gas_token_id: reader.read8u()?,
            data_token_id: reader.read8u()?,
            minimum_gas_offer: reader.read8u()?,
            data_escrow_per_row: reader.read8u()?,
            gas_fee_transfer: reader.read8u()?,
            gas_fee_query: reader.read8u()?,
            gas_fee_create_token_base: reader.read8u()?,
            gas_fee_create_token_symbol: reader.read8u()?,
            gas_fee_create_token_series: reader.read8u()?,
            gas_fee_per_byte: reader.read8u()?,
            gas_fee_register_name: reader.read8u()?,
            gas_burn_ratio_mul: reader.read8u()?,
            gas_burn_ratio_shift: reader.read1()?,
            ..Self::default()
        };
        if config.version == 0 {
            // Version-0 rows carry no v2 tail; the defaults above already zero it.
            return Ok(config);
        }
        // version >= 1: the tail is mandatory; a truncated image errors (end of stream).
        config.minimum_gas_bill = reader.read8u()?;
        config.gas_producer_ratio_mul = reader.read8u()?;
        config.gas_producer_ratio_shift = reader.read1()?;
        config.gas_dapp_ratio_mul = reader.read8u()?;
        config.gas_dapp_ratio_shift = reader.read1()?;
        config.policy_fee_create_token_base = reader.read8u()?;
        config.policy_fee_create_token_symbol = reader.read8u()?;
        config.policy_fee_create_token_series = reader.read8u()?;
        config.policy_fee_register_name = reader.read8u()?;
        config.legacy_data_escrow_per_row = reader.read8u()?;
        Ok(config)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TokensConfig {
    pub flags: TokensConfigFlags,
}

impl CarbonSerializable for TokensConfig {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        writer.write1(self.flags.bits());
        Ok(())
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self {
            flags: TokensConfigFlags::from_bits_retain(reader.read1()?),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenInfo {
    pub max_supply: IntX,
    pub flags: TokenFlags,
    pub decimals: u8,
    pub owner: Bytes32,
    pub symbol: SmallString,
    pub metadata: Vec<u8>,
    pub token_schemas: Vec<u8>,
}

impl CarbonSerializable for TokenInfo {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        self.max_supply.write_carbon(writer)?;
        writer.write1(self.flags.bits());
        writer.write1(self.decimals);
        writer.write32(self.owner);
        self.symbol.write_carbon(writer)?;
        writer.write_byte_array(&self.metadata)?;
        if self.flags.contains(TokenFlags::NON_FUNGIBLE) {
            writer.write_byte_array(&self.token_schemas)?;
        }
        Ok(())
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        let max_supply = IntX::read_carbon(reader)?;
        let flags = TokenFlags::from_bits_retain(reader.read1()?);
        let decimals = reader.read1()?;
        let owner = reader.read32()?;
        let symbol = SmallString::read_carbon(reader)?;
        let metadata = reader.read_byte_array()?;
        let token_schemas = if flags.contains(TokenFlags::NON_FUNGIBLE) {
            reader.read_byte_array()?
        } else {
            Vec::new()
        };
        Ok(Self {
            max_supply,
            flags,
            decimals,
            owner,
            symbol,
            metadata,
            token_schemas,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SeriesInfo {
    pub max_mint: u32,
    pub max_supply: u32,
    pub owner: Bytes32,
    pub metadata: Vec<u8>,
    pub rom: VMStructSchema,
    pub ram: VMStructSchema,
}

impl CarbonSerializable for SeriesInfo {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        writer.write4u(self.max_mint);
        writer.write4u(self.max_supply);
        writer.write32(self.owner);
        writer.write_byte_array(&self.metadata)?;
        self.rom.write_carbon(writer)?;
        self.ram.write_carbon(writer)
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self {
            max_mint: reader.read4u()?,
            max_supply: reader.read4u()?,
            owner: reader.read32()?,
            metadata: reader.read_byte_array()?,
            rom: VMStructSchema::read_carbon(reader)?,
            ram: VMStructSchema::read_carbon(reader)?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NFTMintInfo {
    pub series_id: u32,
    pub rom: Vec<u8>,
    pub ram: Vec<u8>,
}

impl CarbonSerializable for NFTMintInfo {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        writer.write4u(self.series_id);
        writer.write_byte_array(&self.rom)?;
        writer.write_byte_array(&self.ram)
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self {
            series_id: reader.read4u()?,
            rom: reader.read_byte_array()?,
            ram: reader.read_byte_array()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MintNonFungibleArgs {
    pub token_id: u64,
    pub address: Bytes32,
    pub tokens: Vec<NFTMintInfo>,
}

impl CarbonSerializable for MintNonFungibleArgs {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        writer.write8u(self.token_id);
        writer.write32(self.address);
        write_carbon_array(writer, &self.tokens)
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self {
            token_id: reader.read8u()?,
            address: reader.read32()?,
            tokens: read_carbon_array(reader)?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CreateTokenSeriesArgs {
    pub token_id: u64,
    pub info: SeriesInfo,
}

impl CarbonSerializable for CreateTokenSeriesArgs {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        writer.write8u(self.token_id);
        self.info.write_carbon(writer)
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self {
            token_id: reader.read8u()?,
            info: SeriesInfo::read_carbon(reader)?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CreateMintedTokenSeriesArgs {
    pub token_id: u64,
    pub info: SeriesInfo,
    pub address: Bytes32,
    pub roms: Vec<Vec<u8>>,
    pub rams: Vec<Vec<u8>>,
}

impl CarbonSerializable for CreateMintedTokenSeriesArgs {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        writer.write8u(self.token_id);
        self.info.write_carbon(writer)?;
        writer.write32(self.address);
        writer.write_byte_arrays(&self.roms)?;
        writer.write_byte_arrays(&self.rams)
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self {
            token_id: reader.read8u()?,
            info: SeriesInfo::read_carbon(reader)?,
            address: reader.read32()?,
            roms: reader.read_byte_arrays()?,
            rams: reader.read_byte_arrays()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PhantasmaNFTMintInfo {
    pub phantasma_series_id: IntX,
    pub rom: Vec<u8>,
    pub ram: Vec<u8>,
}

impl CarbonSerializable for PhantasmaNFTMintInfo {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        self.phantasma_series_id.write_carbon(writer)?;
        writer.write_byte_array(&self.rom)?;
        writer.write_byte_array(&self.ram)
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self {
            phantasma_series_id: IntX::read_carbon(reader)?,
            rom: reader.read_byte_array()?,
            ram: reader.read_byte_array()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MintPhantasmaNonFungibleArgs {
    pub token_id: u64,
    pub address: Bytes32,
    pub tokens: Vec<PhantasmaNFTMintInfo>,
}

impl CarbonSerializable for MintPhantasmaNonFungibleArgs {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        writer.write8u(self.token_id);
        writer.write32(self.address);
        write_carbon_array(writer, &self.tokens)
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self {
            token_id: reader.read8u()?,
            address: reader.read32()?,
            tokens: read_carbon_array(reader)?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PhantasmaNFTMintResult {
    pub phantasma_nft_id: Bytes32,
    pub carbon_instance_id: u64,
}

impl CarbonSerializable for PhantasmaNFTMintResult {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        writer.write32(self.phantasma_nft_id);
        writer.write8u(self.carbon_instance_id);
        Ok(())
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self {
            phantasma_nft_id: reader.read32()?,
            carbon_instance_id: reader.read8u()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MintFungibleArgs {
    pub token_id: u64,
    pub to: Bytes32,
    pub amount: IntX,
}

impl CarbonSerializable for MintFungibleArgs {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        writer.write8u(self.token_id);
        writer.write32(self.to);
        self.amount.write_carbon(writer)
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self {
            token_id: reader.read8u()?,
            to: reader.read32()?,
            amount: IntX::read_carbon(reader)?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TransferFungibleArgs {
    pub to: Bytes32,
    pub from_address: Bytes32,
    pub token_id: u64,
    pub amount: IntX,
}

impl CarbonSerializable for TransferFungibleArgs {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        writer.write32(self.to);
        writer.write32(self.from_address);
        writer.write8u(self.token_id);
        self.amount.write_carbon(writer)
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self {
            to: reader.read32()?,
            from_address: reader.read32()?,
            token_id: reader.read8u()?,
            amount: IntX::read_carbon(reader)?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TransferNonFungibleArgs {
    pub to: Bytes32,
    pub from_address: Bytes32,
    pub token_id: u64,
    pub instance_ids: Vec<u64>,
}

impl CarbonSerializable for TransferNonFungibleArgs {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        writer.write32(self.to);
        writer.write32(self.from_address);
        writer.write8u(self.token_id);
        writer.write_u64_array(&self.instance_ids)
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self {
            to: reader.read32()?,
            from_address: reader.read32()?,
            token_id: reader.read8u()?,
            instance_ids: reader.read_u64_array()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BurnFungibleArgs {
    pub token_id: u64,
    pub from_address: Bytes32,
    pub amount: IntX,
}

impl CarbonSerializable for BurnFungibleArgs {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        writer.write8u(self.token_id);
        writer.write32(self.from_address);
        self.amount.write_carbon(writer)
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self {
            token_id: reader.read8u()?,
            from_address: reader.read32()?,
            amount: IntX::read_carbon(reader)?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BurnNonFungibleArgs {
    pub token_id: u64,
    pub from_address: Bytes32,
    pub instance_ids: Vec<u64>,
}

impl CarbonSerializable for BurnNonFungibleArgs {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        writer.write8u(self.token_id);
        writer.write32(self.from_address);
        writer.write_u64_array(&self.instance_ids)
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self {
            token_id: reader.read8u()?,
            from_address: reader.read32()?,
            instance_ids: reader.read_u64_array()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UpdateTokenMetadataArgs {
    pub token_id: u64,
    pub metadata: VMDynamicStruct,
}

impl CarbonSerializable for UpdateTokenMetadataArgs {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        writer.write8u(self.token_id);
        self.metadata.write_carbon(writer)
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self {
            token_id: reader.read8u()?,
            metadata: VMDynamicStruct::read_carbon(reader)?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UpdateSeriesMetadataArgs {
    pub token_id: u64,
    pub series_id: u32,
    pub metadata: Vec<u8>,
}

impl CarbonSerializable for UpdateSeriesMetadataArgs {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        writer.write8u(self.token_id);
        writer.write4u(self.series_id);
        writer.write_byte_array(&self.metadata)
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self {
            token_id: reader.read8u()?,
            series_id: reader.read4u()?,
            metadata: reader.read_byte_array()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenListing {
    pub listing_type: ListingType,
    pub seller: Bytes32,
    pub quote_token_id: u64,
    pub price: IntX,
    pub start_date: i64,
    pub end_date: i64,
}

impl Default for TokenListing {
    fn default() -> Self {
        Self {
            listing_type: ListingType::FixedPrice,
            seller: EMPTY_BYTES32,
            quote_token_id: 0,
            price: IntX::default(),
            start_date: 0,
            end_date: 0,
        }
    }
}

impl CarbonSerializable for TokenListing {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        writer.write1(self.listing_type as u8);
        writer.write32(self.seller);
        writer.write8u(self.quote_token_id);
        self.price.write_carbon(writer)?;
        writer.write8(self.start_date);
        writer.write8(self.end_date);
        Ok(())
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        let listing_type = match reader.read1()? {
            0 => ListingType::FixedPrice,
            value => return serialization(format!("unsupported listing type: {value}")),
        };
        Ok(Self {
            listing_type,
            seller: reader.read32()?,
            quote_token_id: reader.read8u()?,
            price: IntX::read_carbon(reader)?,
            start_date: reader.read8()?,
            end_date: reader.read8()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarketConfig {
    pub minimum_listing_time: u64,
    pub maximum_listing_time: u64,
    pub delisting_grace: u64,
    pub flags: MarketConfigFlags,
}

impl Default for MarketConfig {
    fn default() -> Self {
        Self {
            minimum_listing_time: MARKET_MINIMUM_LISTING_TIME_MS,
            maximum_listing_time: MARKET_MAXIMUM_LISTING_TIME_MS,
            delisting_grace: MARKET_DELISTING_GRACE_MS,
            flags: MarketConfigFlags::PRICE_REQUIRED | MarketConfigFlags::ENFORCE_ROYALTIES,
        }
    }
}

impl CarbonSerializable for MarketConfig {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        writer.write8u(self.minimum_listing_time);
        writer.write8u(self.maximum_listing_time);
        writer.write8u(self.delisting_grace);
        writer.write4u(self.flags.bits());
        Ok(())
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self {
            minimum_listing_time: reader.read8u()?,
            maximum_listing_time: reader.read8u()?,
            delisting_grace: reader.read8u()?,
            flags: MarketConfigFlags::from_bits_retain(reader.read4u()?),
        })
    }
}

pub fn default_market_config() -> MarketConfig {
    MarketConfig::default()
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MarketSellTokenArgs {
    pub from_address: Bytes32,
    pub token_id: u64,
    pub instance_id: u64,
    pub quote_token_id: u64,
    pub price: IntX,
    pub end_date: i64,
}

impl CarbonSerializable for MarketSellTokenArgs {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        writer.write32(self.from_address);
        writer.write8u(self.token_id);
        writer.write8u(self.instance_id);
        writer.write8u(self.quote_token_id);
        self.price.write_carbon(writer)?;
        writer.write8(self.end_date);
        Ok(())
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self {
            from_address: reader.read32()?,
            token_id: reader.read8u()?,
            instance_id: reader.read8u()?,
            quote_token_id: reader.read8u()?,
            price: IntX::read_carbon(reader)?,
            end_date: reader.read8()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarketSellTokenByIdArgs {
    pub from_address: Bytes32,
    pub symbol: SmallString,
    pub instance_id: VMDynamicVariable,
    pub quote_symbol: SmallString,
    pub price: IntX,
    pub end_date: i64,
}

impl Default for MarketSellTokenByIdArgs {
    fn default() -> Self {
        Self {
            from_address: EMPTY_BYTES32,
            symbol: SmallString::default(),
            instance_id: VMDynamicVariable::int64(0),
            quote_symbol: SmallString::default(),
            price: IntX::default(),
            end_date: 0,
        }
    }
}

impl CarbonSerializable for MarketSellTokenByIdArgs {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        writer.write32(self.from_address);
        self.symbol.write_carbon(writer)?;
        self.instance_id.write_carbon(writer)?;
        self.quote_symbol.write_carbon(writer)?;
        self.price.write_carbon(writer)?;
        writer.write8(self.end_date);
        Ok(())
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self {
            from_address: reader.read32()?,
            symbol: SmallString::read_carbon(reader)?,
            instance_id: VMDynamicVariable::read_carbon(reader)?,
            quote_symbol: SmallString::read_carbon(reader)?,
            price: IntX::read_carbon(reader)?,
            end_date: reader.read8()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MarketCancelSaleArgs {
    pub token_id: u64,
    pub instance_id: u64,
}

impl CarbonSerializable for MarketCancelSaleArgs {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        writer.write8u(self.token_id);
        writer.write8u(self.instance_id);
        Ok(())
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self {
            token_id: reader.read8u()?,
            instance_id: reader.read8u()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarketCancelSaleByIdArgs {
    pub symbol: SmallString,
    pub instance_id: VMDynamicVariable,
}

impl Default for MarketCancelSaleByIdArgs {
    fn default() -> Self {
        Self {
            symbol: SmallString::default(),
            instance_id: VMDynamicVariable::int64(0),
        }
    }
}

impl CarbonSerializable for MarketCancelSaleByIdArgs {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        self.symbol.write_carbon(writer)?;
        self.instance_id.write_carbon(writer)
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self {
            symbol: SmallString::read_carbon(reader)?,
            instance_id: VMDynamicVariable::read_carbon(reader)?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MarketBuyTokenArgs {
    pub from_address: Bytes32,
    pub token_id: u64,
    pub instance_id: u64,
}

impl CarbonSerializable for MarketBuyTokenArgs {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        writer.write32(self.from_address);
        writer.write8u(self.token_id);
        writer.write8u(self.instance_id);
        Ok(())
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self {
            from_address: reader.read32()?,
            token_id: reader.read8u()?,
            instance_id: reader.read8u()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarketBuyTokenByIdArgs {
    pub from_address: Bytes32,
    pub symbol: SmallString,
    pub instance_id: VMDynamicVariable,
}

impl Default for MarketBuyTokenByIdArgs {
    fn default() -> Self {
        Self {
            from_address: EMPTY_BYTES32,
            symbol: SmallString::default(),
            instance_id: VMDynamicVariable::int64(0),
        }
    }
}

impl CarbonSerializable for MarketBuyTokenByIdArgs {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        writer.write32(self.from_address);
        self.symbol.write_carbon(writer)?;
        self.instance_id.write_carbon(writer)
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self {
            from_address: reader.read32()?,
            symbol: SmallString::read_carbon(reader)?,
            instance_id: VMDynamicVariable::read_carbon(reader)?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MarketGetTokenListingCountArgs {
    pub token_id: u64,
}

impl CarbonSerializable for MarketGetTokenListingCountArgs {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        writer.write8u(self.token_id);
        Ok(())
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self {
            token_id: reader.read8u()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MarketGetTokenListingInfoArgs {
    pub token_id: u64,
    pub instance_id: u64,
}

impl CarbonSerializable for MarketGetTokenListingInfoArgs {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        writer.write8u(self.token_id);
        writer.write8u(self.instance_id);
        Ok(())
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self {
            token_id: reader.read8u()?,
            instance_id: reader.read8u()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarketGetTokenListingInfoByIdArgs {
    pub symbol: SmallString,
    pub instance_id: VMDynamicVariable,
}

impl Default for MarketGetTokenListingInfoByIdArgs {
    fn default() -> Self {
        Self {
            symbol: SmallString::default(),
            instance_id: VMDynamicVariable::int64(0),
        }
    }
}

impl CarbonSerializable for MarketGetTokenListingInfoByIdArgs {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        self.symbol.write_carbon(writer)?;
        self.instance_id.write_carbon(writer)
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self {
            symbol: SmallString::read_carbon(reader)?,
            instance_id: VMDynamicVariable::read_carbon(reader)?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TxMsgCall {
    pub module_id: u32,
    pub method_id: u32,
    pub args: Vec<u8>,
    pub sections: Option<MsgCallArgSections>,
}

impl CarbonSerializable for TxMsgCall {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        writer.write4u(self.module_id);
        writer.write4u(self.method_id);
        if let Some(sections) = &self.sections {
            if sections.has_sections() {
                return sections.write_carbon(writer);
            }
        }
        writer.write4(ensure_u32_len(self.args.len())? as i32);
        writer.write(&self.args);
        Ok(())
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        let module_id = reader.read4u()?;
        let method_id = reader.read4u()?;
        let len = reader.read4()?;
        if len >= 0 {
            return Ok(Self {
                module_id,
                method_id,
                args: reader.read(len as usize)?,
                sections: None,
            });
        }
        Ok(Self {
            module_id,
            method_id,
            args: Vec::new(),
            sections: Some(MsgCallArgSections::read_with_count(reader, len)?),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CallArgSection {
    pub register_offset: i32,
    pub args: Vec<u8>,
}

impl CarbonSerializable for CallArgSection {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        if self.register_offset < 0 {
            writer.write4(self.register_offset);
            return Ok(());
        }
        writer.write4(ensure_u32_len(self.args.len())? as i32);
        writer.write(&self.args);
        Ok(())
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        let value = reader.read4()?;
        if value < 0 {
            return Ok(Self {
                register_offset: value,
                args: Vec::new(),
            });
        }
        Ok(Self {
            register_offset: 0,
            args: reader.read(value as usize)?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MsgCallArgSections {
    pub sections: Vec<CallArgSection>,
}

impl MsgCallArgSections {
    pub fn has_sections(&self) -> bool {
        !self.sections.is_empty()
    }

    pub fn read_with_count(reader: &mut CarbonReader<'_>, count_negative: i32) -> Result<Self> {
        if count_negative >= 0 {
            return serialization("arg sections count must be negative");
        }
        let count = (-count_negative) as usize;
        let mut sections = Vec::with_capacity(count);
        for _ in 0..count {
            sections.push(CallArgSection::read_carbon(reader)?);
        }
        Ok(Self { sections })
    }
}

impl CarbonSerializable for MsgCallArgSections {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        if self.sections.is_empty() {
            return serialization("arg sections are empty");
        }
        writer.write4(-(self.sections.len() as i32));
        for section in &self.sections {
            section.write_carbon(writer)?;
        }
        Ok(())
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        let count = reader.read4()?;
        Self::read_with_count(reader, count)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TxMsgCallMulti {
    pub calls: Vec<TxMsgCall>,
}

impl CarbonSerializable for TxMsgCallMulti {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        write_carbon_array(writer, &self.calls)
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self {
            calls: read_carbon_array(reader)?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TxMsgSpecialResolution {
    pub resolution_id: u64,
    pub calls: Vec<TxMsgCall>,
}

impl CarbonSerializable for TxMsgSpecialResolution {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        writer.write8u(self.resolution_id);
        write_carbon_array(writer, &self.calls)
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self {
            resolution_id: reader.read8u()?,
            calls: read_carbon_array(reader)?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TxMsgTransferFungible {
    pub to: Bytes32,
    pub token_id: u64,
    pub amount: u64,
}

impl CarbonSerializable for TxMsgTransferFungible {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        writer.write32(self.to);
        writer.write8u(self.token_id);
        writer.write8u(self.amount);
        Ok(())
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self {
            to: reader.read32()?,
            token_id: reader.read8u()?,
            amount: reader.read8u()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TxMsgTransferFungibleGasPayer {
    pub to: Bytes32,
    pub from_address: Bytes32,
    pub token_id: u64,
    pub amount: u64,
}

impl CarbonSerializable for TxMsgTransferFungibleGasPayer {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        writer.write32(self.to);
        writer.write32(self.from_address);
        writer.write8u(self.token_id);
        writer.write8u(self.amount);
        Ok(())
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self {
            to: reader.read32()?,
            from_address: reader.read32()?,
            token_id: reader.read8u()?,
            amount: reader.read8u()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TxMsgTransferNonFungibleSingle {
    pub to: Bytes32,
    pub token_id: u64,
    pub instance_id: u64,
}

impl CarbonSerializable for TxMsgTransferNonFungibleSingle {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        writer.write32(self.to);
        writer.write8u(self.token_id);
        writer.write8u(self.instance_id);
        Ok(())
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self {
            to: reader.read32()?,
            token_id: reader.read8u()?,
            instance_id: reader.read8u()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TxMsgTransferNonFungibleSingleGasPayer {
    pub to: Bytes32,
    pub from_address: Bytes32,
    pub token_id: u64,
    pub instance_id: u64,
}

impl CarbonSerializable for TxMsgTransferNonFungibleSingleGasPayer {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        writer.write32(self.to);
        writer.write32(self.from_address);
        writer.write8u(self.token_id);
        writer.write8u(self.instance_id);
        Ok(())
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self {
            to: reader.read32()?,
            from_address: reader.read32()?,
            token_id: reader.read8u()?,
            instance_id: reader.read8u()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TxMsgTransferNonFungibleMulti {
    pub to: Bytes32,
    pub token_id: u64,
    pub instance_ids: Vec<u64>,
}

impl CarbonSerializable for TxMsgTransferNonFungibleMulti {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        writer.write32(self.to);
        writer.write8u(self.token_id);
        writer.write_u64_array(&self.instance_ids)
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self {
            to: reader.read32()?,
            token_id: reader.read8u()?,
            instance_ids: reader.read_u64_array()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TxMsgTransferNonFungibleMultiGasPayer {
    pub to: Bytes32,
    pub from_address: Bytes32,
    pub token_id: u64,
    pub instance_ids: Vec<u64>,
}

impl CarbonSerializable for TxMsgTransferNonFungibleMultiGasPayer {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        writer.write32(self.to);
        writer.write32(self.from_address);
        writer.write8u(self.token_id);
        writer.write_u64_array(&self.instance_ids)
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self {
            to: reader.read32()?,
            from_address: reader.read32()?,
            token_id: reader.read8u()?,
            instance_ids: reader.read_u64_array()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TxMsgMintFungible {
    pub token_id: u64,
    pub to: Bytes32,
    pub amount: IntX,
}

impl CarbonSerializable for TxMsgMintFungible {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        writer.write8u(self.token_id);
        writer.write32(self.to);
        self.amount.write_carbon(writer)
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self {
            token_id: reader.read8u()?,
            to: reader.read32()?,
            amount: IntX::read_carbon(reader)?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TxMsgBurnFungible {
    pub token_id: u64,
    pub amount: IntX,
}

impl CarbonSerializable for TxMsgBurnFungible {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        writer.write8u(self.token_id);
        self.amount.write_carbon(writer)
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self {
            token_id: reader.read8u()?,
            amount: IntX::read_carbon(reader)?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TxMsgBurnFungibleGasPayer {
    pub token_id: u64,
    pub from_address: Bytes32,
    pub amount: IntX,
}

impl CarbonSerializable for TxMsgBurnFungibleGasPayer {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        writer.write8u(self.token_id);
        writer.write32(self.from_address);
        self.amount.write_carbon(writer)
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self {
            token_id: reader.read8u()?,
            from_address: reader.read32()?,
            amount: IntX::read_carbon(reader)?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TxMsgMintNonFungible {
    pub token_id: u64,
    pub to: Bytes32,
    pub series_id: u32,
    pub rom: Vec<u8>,
    pub ram: Vec<u8>,
}

impl CarbonSerializable for TxMsgMintNonFungible {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        writer.write8u(self.token_id);
        writer.write32(self.to);
        writer.write4u(self.series_id);
        writer.write_byte_array(&self.rom)?;
        writer.write_byte_array(&self.ram)
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self {
            token_id: reader.read8u()?,
            to: reader.read32()?,
            series_id: reader.read4u()?,
            rom: reader.read_byte_array()?,
            ram: reader.read_byte_array()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TxMsgBurnNonFungible {
    pub token_id: u64,
    pub instance_id: u64,
}

impl CarbonSerializable for TxMsgBurnNonFungible {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        writer.write8u(self.token_id);
        writer.write8u(self.instance_id);
        Ok(())
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self {
            token_id: reader.read8u()?,
            instance_id: reader.read8u()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TxMsgBurnNonFungibleGasPayer {
    pub token_id: u64,
    pub from_address: Bytes32,
    pub instance_id: u64,
}

impl CarbonSerializable for TxMsgBurnNonFungibleGasPayer {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        writer.write8u(self.token_id);
        writer.write32(self.from_address);
        writer.write8u(self.instance_id);
        Ok(())
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self {
            token_id: reader.read8u()?,
            from_address: reader.read32()?,
            instance_id: reader.read8u()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TxMsgTrade {
    pub transfer_f: Vec<TxMsgTransferFungibleGasPayer>,
    pub transfer_n: Vec<TxMsgTransferNonFungibleSingleGasPayer>,
    pub mint_f: Vec<TxMsgMintFungible>,
    pub burn_f: Vec<TxMsgBurnFungibleGasPayer>,
    pub mint_n: Vec<TxMsgMintNonFungible>,
    pub burn_n: Vec<TxMsgBurnNonFungibleGasPayer>,
}

impl CarbonSerializable for TxMsgTrade {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        write_carbon_array(writer, &self.transfer_f)?;
        write_carbon_array(writer, &self.transfer_n)?;
        write_carbon_array(writer, &self.mint_f)?;
        write_carbon_array(writer, &self.burn_f)?;
        write_carbon_array(writer, &self.mint_n)?;
        write_carbon_array(writer, &self.burn_n)
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self {
            transfer_f: read_carbon_array(reader)?,
            transfer_n: read_carbon_array(reader)?,
            mint_f: read_carbon_array(reader)?,
            burn_f: read_carbon_array(reader)?,
            mint_n: read_carbon_array(reader)?,
            burn_n: read_carbon_array(reader)?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TxMsgPhantasma {
    pub nexus: SmallString,
    pub chain: SmallString,
    pub script: Vec<u8>,
}

impl CarbonSerializable for TxMsgPhantasma {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        self.nexus.write_carbon(writer)?;
        self.chain.write_carbon(writer)?;
        writer.write_byte_array(&self.script)
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self {
            nexus: SmallString::read_carbon(reader)?,
            chain: SmallString::read_carbon(reader)?,
            script: reader.read_byte_array()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TxMsgPhantasmaRaw {
    pub transaction: Vec<u8>,
}

impl CarbonSerializable for TxMsgPhantasmaRaw {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        writer.write_byte_array(&self.transaction)
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self {
            transaction: reader.read_byte_array()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TxPayload {
    Call(TxMsgCall),
    CallMulti(TxMsgCallMulti),
    Trade(TxMsgTrade),
    TransferFungible(TxMsgTransferFungible),
    TransferFungibleGasPayer(TxMsgTransferFungibleGasPayer),
    TransferNonFungibleSingle(TxMsgTransferNonFungibleSingle),
    TransferNonFungibleSingleGasPayer(TxMsgTransferNonFungibleSingleGasPayer),
    TransferNonFungibleMulti(TxMsgTransferNonFungibleMulti),
    TransferNonFungibleMultiGasPayer(TxMsgTransferNonFungibleMultiGasPayer),
    MintFungible(TxMsgMintFungible),
    BurnFungible(TxMsgBurnFungible),
    BurnFungibleGasPayer(TxMsgBurnFungibleGasPayer),
    MintNonFungible(TxMsgMintNonFungible),
    BurnNonFungible(TxMsgBurnNonFungible),
    BurnNonFungibleGasPayer(TxMsgBurnNonFungibleGasPayer),
    Phantasma(TxMsgPhantasma),
    PhantasmaRaw(TxMsgPhantasmaRaw),
}

impl TxPayload {
    pub fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        match self {
            Self::Call(value) => value.write_carbon(writer),
            Self::CallMulti(value) => value.write_carbon(writer),
            Self::Trade(value) => value.write_carbon(writer),
            Self::TransferFungible(value) => value.write_carbon(writer),
            Self::TransferFungibleGasPayer(value) => value.write_carbon(writer),
            Self::TransferNonFungibleSingle(value) => value.write_carbon(writer),
            Self::TransferNonFungibleSingleGasPayer(value) => value.write_carbon(writer),
            Self::TransferNonFungibleMulti(value) => value.write_carbon(writer),
            Self::TransferNonFungibleMultiGasPayer(value) => value.write_carbon(writer),
            Self::MintFungible(value) => value.write_carbon(writer),
            Self::BurnFungible(value) => value.write_carbon(writer),
            Self::BurnFungibleGasPayer(value) => value.write_carbon(writer),
            Self::MintNonFungible(value) => value.write_carbon(writer),
            Self::BurnNonFungible(value) => value.write_carbon(writer),
            Self::BurnNonFungibleGasPayer(value) => value.write_carbon(writer),
            Self::Phantasma(value) => value.write_carbon(writer),
            Self::PhantasmaRaw(value) => value.write_carbon(writer),
        }
    }

    pub fn from_type(tx_type: TxType, reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(match tx_type {
            TxType::Call => Self::Call(TxMsgCall::read_carbon(reader)?),
            TxType::CallMulti => Self::CallMulti(TxMsgCallMulti::read_carbon(reader)?),
            TxType::Trade => Self::Trade(TxMsgTrade::read_carbon(reader)?),
            TxType::TransferFungible => {
                Self::TransferFungible(TxMsgTransferFungible::read_carbon(reader)?)
            }
            TxType::TransferFungibleGasPayer => {
                Self::TransferFungibleGasPayer(TxMsgTransferFungibleGasPayer::read_carbon(reader)?)
            }
            TxType::TransferNonFungibleSingle => Self::TransferNonFungibleSingle(
                TxMsgTransferNonFungibleSingle::read_carbon(reader)?,
            ),
            TxType::TransferNonFungibleSingleGasPayer => Self::TransferNonFungibleSingleGasPayer(
                TxMsgTransferNonFungibleSingleGasPayer::read_carbon(reader)?,
            ),
            TxType::TransferNonFungibleMulti => {
                Self::TransferNonFungibleMulti(TxMsgTransferNonFungibleMulti::read_carbon(reader)?)
            }
            TxType::TransferNonFungibleMultiGasPayer => Self::TransferNonFungibleMultiGasPayer(
                TxMsgTransferNonFungibleMultiGasPayer::read_carbon(reader)?,
            ),
            TxType::MintFungible => Self::MintFungible(TxMsgMintFungible::read_carbon(reader)?),
            TxType::BurnFungible => Self::BurnFungible(TxMsgBurnFungible::read_carbon(reader)?),
            TxType::BurnFungibleGasPayer => {
                Self::BurnFungibleGasPayer(TxMsgBurnFungibleGasPayer::read_carbon(reader)?)
            }
            TxType::MintNonFungible => {
                Self::MintNonFungible(TxMsgMintNonFungible::read_carbon(reader)?)
            }
            TxType::BurnNonFungible => {
                Self::BurnNonFungible(TxMsgBurnNonFungible::read_carbon(reader)?)
            }
            TxType::BurnNonFungibleGasPayer => {
                Self::BurnNonFungibleGasPayer(TxMsgBurnNonFungibleGasPayer::read_carbon(reader)?)
            }
            TxType::Phantasma => Self::Phantasma(TxMsgPhantasma::read_carbon(reader)?),
            TxType::PhantasmaRaw => Self::PhantasmaRaw(TxMsgPhantasmaRaw::read_carbon(reader)?),
        })
    }

    pub fn from_address(&self) -> Bytes32 {
        match self {
            Self::TransferFungibleGasPayer(value) => value.from_address,
            Self::TransferNonFungibleSingleGasPayer(value) => value.from_address,
            Self::TransferNonFungibleMultiGasPayer(value) => value.from_address,
            Self::BurnFungibleGasPayer(value) => value.from_address,
            Self::BurnNonFungibleGasPayer(value) => value.from_address,
            _ => EMPTY_BYTES32,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TxMsg {
    pub tx_type: TxType,
    pub expiry: i64,
    pub max_gas: u64,
    pub max_data: u64,
    pub gas_from: Bytes32,
    pub payload: SmallString,
    pub msg: TxPayload,
}

impl CarbonSerializable for TxMsg {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        writer.write1(self.tx_type as u8);
        writer.write8(self.expiry);
        writer.write8u(self.max_gas);
        writer.write8u(self.max_data);
        writer.write32(self.gas_from);
        self.payload.write_carbon(writer)?;
        self.msg.write_carbon(writer)
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        let tx_type = TxType::try_from(reader.read1()?)?;
        let expiry = reader.read8()?;
        let max_gas = reader.read8u()?;
        let max_data = reader.read8u()?;
        let gas_from = reader.read32()?;
        let payload = SmallString::read_carbon(reader)?;
        let msg = TxPayload::from_type(tx_type, reader)?;
        Ok(Self {
            tx_type,
            expiry,
            max_gas,
            max_data,
            gas_from,
            payload,
            msg,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Witness {
    pub address: Bytes32,
    pub signature: Bytes64,
}

impl CarbonSerializable for Witness {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        writer.write32(self.address);
        writer.write64(self.signature);
        Ok(())
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        Ok(Self {
            address: reader.read32()?,
            signature: reader.read64()?,
        })
    }
}

/// A transaction message with its witness signatures, in the envelope layout the chain reads:
///
/// - the native single-witness types append one bare 64-byte signature by `gas_from`;
/// - the gas-payer types append two bare signatures: first the gas payer (`gas_from`), then the
///   token owner (the payload's `from_address`), which the node resolves from the message rather
///   than from the envelope;
/// - Call, CallMulti, Trade and Phantasma append a length-prefixed array of (address, signature)
///   witnesses composed by the caller;
/// - PhantasmaRaw carries no witnesses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedTxMsg {
    pub msg: TxMsg,
    pub witnesses: Vec<Witness>,
}

/// Addresses whose signatures the envelope of `msg` must carry, in envelope order, for the types
/// whose witness set the message fixes; `None` for the witness-array types (Call, CallMulti, Trade,
/// Phantasma), whose witnesses the caller chooses. PhantasmaRaw fixes an empty set.
pub fn required_witnesses(msg: &TxMsg) -> Option<Vec<Bytes32>> {
    match msg.tx_type {
        TxType::TransferFungible
        | TxType::TransferNonFungibleSingle
        | TxType::TransferNonFungibleMulti
        | TxType::MintFungible
        | TxType::BurnFungible
        | TxType::MintNonFungible
        | TxType::BurnNonFungible => Some(vec![msg.gas_from]),
        TxType::TransferFungibleGasPayer
        | TxType::TransferNonFungibleSingleGasPayer
        | TxType::TransferNonFungibleMultiGasPayer
        | TxType::BurnFungibleGasPayer
        | TxType::BurnNonFungibleGasPayer => Some(vec![msg.gas_from, msg.msg.from_address()]),
        TxType::PhantasmaRaw => Some(Vec::new()),
        TxType::Call | TxType::CallMulti | TxType::Trade | TxType::Phantasma => None,
    }
}

/// The size in bytes of `msg` once signed. That is the envelope the block carries and gas model v2
/// bills. No key is needed: signatures are fixed-width, so zero-filled placeholder witnesses
/// serialize to exactly the signed length.
///
/// The witness set is the one the message requires. For the witness-array types (Call, CallMulti,
/// Trade, Phantasma) pass how many witnesses will sign; `None` sizes one. Every other type fixes its
/// own count, and a stated count must agree with it. A fee kind cannot tell a two-signature
/// gas-payer message from its one-signature form, so a wrong count here would size the envelope 64
/// bytes short and under-offer the transaction.
pub fn envelope_bytes(msg: &TxMsg, witness_count: Option<u32>) -> Result<u32> {
    let addresses = match required_witnesses(msg) {
        Some(required) => {
            if let Some(count) = witness_count {
                if count as usize != required.len() {
                    return builder(format!(
                        "{:?} carries {} witness(es), not {count}",
                        msg.tx_type,
                        required.len()
                    ));
                }
            }
            required
        }
        None => {
            // Placeholder set of a witness-array envelope: the gas payer, which the node requires
            // to be a witness, then anonymous fillers. Only the count affects the size.
            let count = witness_count.unwrap_or(1);
            if count == 0 {
                return builder(format!(
                    "{:?} needs at least one witness, not 0",
                    msg.tx_type
                ));
            }
            let mut addresses = vec![EMPTY_BYTES32; count as usize];
            addresses[0] = msg.gas_from;
            addresses
        }
    };
    let placeholders = SignedTxMsg {
        msg: msg.clone(),
        witnesses: addresses
            .into_iter()
            .map(|address| Witness {
                address,
                signature: EMPTY_BYTES64,
            })
            .collect(),
    };
    let encoded = serialize(&placeholders)?;
    u32::try_from(encoded.len())
        .map_err(|_| PhantasmaError::Builder("envelope exceeds u32 bytes".into()))
}

impl CarbonSerializable for SignedTxMsg {
    fn write_carbon(&self, writer: &mut CarbonWriter) -> Result<()> {
        self.msg.write_carbon(writer)?;
        match self.msg.tx_type {
            TxType::TransferFungible
            | TxType::TransferNonFungibleSingle
            | TxType::TransferNonFungibleMulti
            | TxType::MintFungible
            | TxType::BurnFungible
            | TxType::MintNonFungible
            | TxType::BurnNonFungible => {
                if self.witnesses.len() != 1 || self.witnesses[0].address != self.msg.gas_from {
                    return serialization("single-witness transaction address mismatch");
                }
                writer.write64(self.witnesses[0].signature);
            }
            TxType::TransferFungibleGasPayer
            | TxType::TransferNonFungibleSingleGasPayer
            | TxType::TransferNonFungibleMultiGasPayer
            | TxType::BurnFungibleGasPayer
            | TxType::BurnNonFungibleGasPayer => {
                if self.witnesses.len() != 2 {
                    return serialization("gas-payer transaction expects 2 witnesses");
                }
                if self.witnesses[0].address != self.msg.gas_from {
                    return serialization("gas witness address mismatch");
                }
                if self.witnesses[1].address != self.msg.msg.from_address() {
                    return serialization("from witness address mismatch");
                }
                writer.write64(self.witnesses[0].signature);
                writer.write64(self.witnesses[1].signature);
            }
            TxType::Call | TxType::CallMulti | TxType::Trade | TxType::Phantasma => {
                // The witness set of these types is the caller's to choose, with one rule the node
                // enforces: the account paying the gas must be among the signers, or the
                // transaction is rejected as "not signed by gas payer". Catching it here names the
                // mistake instead of spending a round trip on it.
                if !self
                    .witnesses
                    .iter()
                    .any(|witness| witness.address == self.msg.gas_from)
                {
                    return serialization("the gas payer must be one of the witnesses");
                }
                write_carbon_array(writer, &self.witnesses)?;
            }
            TxType::PhantasmaRaw => {
                if !self.witnesses.is_empty() {
                    return serialization("raw Phantasma transaction must not contain witnesses");
                }
            }
        }
        Ok(())
    }

    fn read_carbon(reader: &mut CarbonReader<'_>) -> Result<Self> {
        let msg = TxMsg::read_carbon(reader)?;
        let witnesses = match msg.tx_type {
            TxType::TransferFungible
            | TxType::TransferNonFungibleSingle
            | TxType::TransferNonFungibleMulti
            | TxType::MintFungible
            | TxType::BurnFungible
            | TxType::MintNonFungible
            | TxType::BurnNonFungible => vec![Witness {
                address: msg.gas_from,
                signature: reader.read64()?,
            }],
            TxType::TransferFungibleGasPayer
            | TxType::TransferNonFungibleSingleGasPayer
            | TxType::TransferNonFungibleMultiGasPayer
            | TxType::BurnFungibleGasPayer
            | TxType::BurnNonFungibleGasPayer => vec![
                Witness {
                    address: msg.gas_from,
                    signature: reader.read64()?,
                },
                Witness {
                    address: msg.msg.from_address(),
                    signature: reader.read64()?,
                },
            ],
            TxType::Call | TxType::CallMulti | TxType::Trade | TxType::Phantasma => {
                read_carbon_array(reader)?
            }
            TxType::PhantasmaRaw => Vec::new(),
        };
        Ok(Self { msg, witnesses })
    }
}

/// The explicit transaction limits a builder writes into the message. Builders carry no prices: a
/// message built without `max_gas` has a zero gas offer, which marks it as not yet planned. Plan it
/// with `PhantasmaRpc::fees().plan` or [`crate::plan_fees`] before signing, or pass the offer
/// here.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TxLimits {
    /// The gas offer in kcal-base (`TxMsg::max_gas`). 0 = unplanned.
    pub max_gas: u64,
    /// The storage-escrow ceiling in data-token atoms (`TxMsg::max_data`).
    pub max_data: u64,
    /// The expiry as a millisecond timestamp (`TxMsg::expiry`). 0 = [`DEFAULT_TX_EXPIRY`] from now.
    /// A flow with a person in it should set this from the chain's own window instead. Examples are
    /// a hardware wallet confirming and a wallet-link round trip. See [`expiry_within`].
    pub expiry: i64,
}

/// The default lifetime of a message a builder stamps.
///
/// The chain reads the expiry in milliseconds and refuses anything at or beyond now + expiryWindow,
/// where expiryWindow is a chain setting whose node default is 60,000 ms. A default has to hold on
/// the shortest window a chain may run, and it is compared against the NODE's clock, so it also has
/// to survive the two clocks disagreeing, so it keeps a quarter of a minute of headroom and not the
/// whole minute. Chains that allow longer report it as expiryWindow in getGasConfig, reachable as
/// `PhantasmaRpc::fees().chain_params()`.
pub const DEFAULT_TX_EXPIRY: Duration = Duration::from_secs(45);

/// The expiry for a message built to be signed and sent now.
pub fn default_expiry() -> i64 {
    now_unix_millis() + DEFAULT_TX_EXPIRY.as_millis() as i64
}

/// The latest expiry a chain with this window will still admit, less a margin for the clock the
/// node compares it against. Use it when a person sits between building a transaction and signing
/// it: the chain's window is usually far longer than [`DEFAULT_TX_EXPIRY`], and the whole of it is
/// available.
///
/// `expiry_window` is the chain's window, from `PhantasmaRpc::fees().chain_params()`. `margin` is
/// the headroom for clock skew and the trip to the node; zero means 5 seconds.
pub fn expiry_within(expiry_window: Duration, margin: Duration) -> Result<i64> {
    if expiry_window.is_zero() {
        return builder("expiry_within: expiry_window must be positive");
    }
    let margin = if margin.is_zero() {
        Duration::from_secs(5)
    } else {
        margin
    };
    let lifetime = expiry_window
        .checked_sub(margin)
        .filter(|lifetime| !lifetime.is_zero())
        .ok_or_else(|| {
            PhantasmaError::Builder(format!(
                "expiry_within: a margin of {margin:?} leaves nothing of a {expiry_window:?} window"
            ))
        })?;
    let lifetime = i64::try_from(lifetime.as_millis())
        .map_err(|_| PhantasmaError::Builder("expiry_within: window overflow".into()))?;
    Ok(now_unix_millis() + lifetime)
}

// Writes the limits into a message the builders assemble.
fn apply_tx_limits(mut msg: TxMsg, limits: TxLimits) -> TxMsg {
    msg.max_gas = limits.max_gas;
    msg.max_data = limits.max_data;
    msg.expiry = if limits.expiry == 0 {
        default_expiry()
    } else {
        limits.expiry
    };
    msg
}

// The native transaction types come in pairs: the plain form, where the account moving the tokens
// also pays the gas and signs alone, and the gas-payer form, where a second account pays the gas
// and both sign. Naming a gas payer in the parameters selects the second form. The builders
// assemble the message only: fees are planned afterwards from the message itself
// (`PhantasmaRpc::fees().plan`, `plan_fees`) and the witnesses sign with `sign_tx_msg` /
// `sign_tx_msg_with`. Unless a max_gas is passed the message carries a zero offer and cannot be
// signed until it is planned.

/// A fungible transfer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TransferFungibleParams {
    pub limits: TxLimits,
    /// The account whose tokens move; always a witness.
    pub from: Bytes32,
    /// A different account that pays the gas and becomes the first witness. `None` = the sender
    /// pays.
    pub gas_payer: Option<Bytes32>,
    pub to: Bytes32,
    pub token_id: u64,
    /// In the token's atoms. A big-fungible token moves this way too. The chain reads the amount as
    /// a signed 64-bit value, so it refuses zero and anything above the int64 maximum. A larger
    /// amount needs a `Token.TransferFungible` module call or a script transfer, whose amounts are big
    /// integers.
    pub amount: u64,
}

/// An NFT transfer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TransferNonFungibleParams {
    pub limits: TxLimits,
    pub from: Bytes32,
    pub gas_payer: Option<Bytes32>,
    pub to: Bytes32,
    pub token_id: u64,
    /// One instance uses the single-instance type, several the multi-instance type.
    pub instance_ids: Vec<u64>,
}

/// A fungible mint.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MintFungibleParams {
    pub limits: TxLimits,
    /// The token owner: pays the gas and signs.
    pub owner: Bytes32,
    pub to: Bytes32,
    pub token_id: u64,
    /// In the token's atoms. Mint and burn carry an [`IntX`] because they also serve big-fungible
    /// tokens, whose balances do not fit a u64; `IntX::from` wraps an ordinary amount.
    pub amount: IntX,
}

/// A fungible burn.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BurnFungibleParams {
    pub limits: TxLimits,
    pub from: Bytes32,
    pub gas_payer: Option<Bytes32>,
    pub token_id: u64,
    /// In the token's atoms, as an [`IntX`] for the same reason as a mint.
    pub amount: IntX,
}

/// An NFT burn.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BurnNonFungibleParams {
    pub limits: TxLimits,
    pub from: Bytes32,
    pub gas_payer: Option<Bytes32>,
    pub token_id: u64,
    pub instance_id: u64,
}

/// Builds a fungible transfer: the plain type, or the gas-payer type when a gas payer is named.
pub fn build_transfer_fungible_tx(p: TransferFungibleParams) -> TxMsg {
    match p.gas_payer {
        Some(gas_payer) => native_tx(
            TxType::TransferFungibleGasPayer,
            gas_payer,
            p.limits,
            TxPayload::TransferFungibleGasPayer(TxMsgTransferFungibleGasPayer {
                to: p.to,
                from_address: p.from,
                token_id: p.token_id,
                amount: p.amount,
            }),
        ),
        None => native_tx(
            TxType::TransferFungible,
            p.from,
            p.limits,
            TxPayload::TransferFungible(TxMsgTransferFungible {
                to: p.to,
                token_id: p.token_id,
                amount: p.amount,
            }),
        ),
    }
}

/// Builds an NFT transfer: the single- or multi-instance type by the instance count, in the plain
/// or the gas-payer form.
pub fn build_transfer_non_fungible_tx(p: TransferNonFungibleParams) -> Result<TxMsg> {
    let Some(&first) = p.instance_ids.first() else {
        return builder("instance_ids must not be empty");
    };
    let single = p.instance_ids.len() == 1;
    Ok(match (p.gas_payer, single) {
        (Some(gas_payer), true) => native_tx(
            TxType::TransferNonFungibleSingleGasPayer,
            gas_payer,
            p.limits,
            TxPayload::TransferNonFungibleSingleGasPayer(TxMsgTransferNonFungibleSingleGasPayer {
                to: p.to,
                from_address: p.from,
                token_id: p.token_id,
                instance_id: first,
            }),
        ),
        (Some(gas_payer), false) => native_tx(
            TxType::TransferNonFungibleMultiGasPayer,
            gas_payer,
            p.limits,
            TxPayload::TransferNonFungibleMultiGasPayer(TxMsgTransferNonFungibleMultiGasPayer {
                to: p.to,
                from_address: p.from,
                token_id: p.token_id,
                instance_ids: p.instance_ids,
            }),
        ),
        (None, true) => native_tx(
            TxType::TransferNonFungibleSingle,
            p.from,
            p.limits,
            TxPayload::TransferNonFungibleSingle(TxMsgTransferNonFungibleSingle {
                to: p.to,
                token_id: p.token_id,
                instance_id: first,
            }),
        ),
        (None, false) => native_tx(
            TxType::TransferNonFungibleMulti,
            p.from,
            p.limits,
            TxPayload::TransferNonFungibleMulti(TxMsgTransferNonFungibleMulti {
                to: p.to,
                token_id: p.token_id,
                instance_ids: p.instance_ids,
            }),
        ),
    })
}

/// Builds a fungible mint, paid and signed by the token owner.
pub fn build_mint_fungible_tx(p: MintFungibleParams) -> TxMsg {
    native_tx(
        TxType::MintFungible,
        p.owner,
        p.limits,
        TxPayload::MintFungible(TxMsgMintFungible {
            token_id: p.token_id,
            to: p.to,
            amount: p.amount,
        }),
    )
}

/// Builds a fungible burn in the plain or the gas-payer form.
pub fn build_burn_fungible_tx(p: BurnFungibleParams) -> TxMsg {
    match p.gas_payer {
        Some(gas_payer) => native_tx(
            TxType::BurnFungibleGasPayer,
            gas_payer,
            p.limits,
            TxPayload::BurnFungibleGasPayer(TxMsgBurnFungibleGasPayer {
                token_id: p.token_id,
                from_address: p.from,
                amount: p.amount,
            }),
        ),
        None => native_tx(
            TxType::BurnFungible,
            p.from,
            p.limits,
            TxPayload::BurnFungible(TxMsgBurnFungible {
                token_id: p.token_id,
                amount: p.amount,
            }),
        ),
    }
}

/// Builds an NFT burn in the plain or the gas-payer form.
pub fn build_burn_non_fungible_tx(p: BurnNonFungibleParams) -> TxMsg {
    match p.gas_payer {
        Some(gas_payer) => native_tx(
            TxType::BurnNonFungibleGasPayer,
            gas_payer,
            p.limits,
            TxPayload::BurnNonFungibleGasPayer(TxMsgBurnNonFungibleGasPayer {
                token_id: p.token_id,
                from_address: p.from,
                instance_id: p.instance_id,
            }),
        ),
        None => native_tx(
            TxType::BurnNonFungible,
            p.from,
            p.limits,
            TxPayload::BurnNonFungible(TxMsgBurnNonFungible {
                token_id: p.token_id,
                instance_id: p.instance_id,
            }),
        ),
    }
}

fn native_tx(tx_type: TxType, gas_from: Bytes32, limits: TxLimits, msg: TxPayload) -> TxMsg {
    apply_tx_limits(
        TxMsg {
            tx_type,
            expiry: 0,
            max_gas: 0,
            max_data: 0,
            gas_from,
            payload: SmallString::default(),
            msg,
        },
        limits,
    )
}

pub fn now_unix_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

pub fn prepare_standard_token_schemas(shared_metadata: bool) -> TokenSchemas {
    let mut series_fields = standard_series_fields();
    let mut rom_fields = standard_nft_fields();
    let metadata_fields = standard_metadata_fields();
    if shared_metadata {
        series_fields.extend(metadata_fields);
    } else {
        rom_fields.extend(metadata_fields);
    }
    TokenSchemas {
        series_metadata: VMStructSchema::new(series_fields),
        rom: VMStructSchema::new(rom_fields),
        ram: VMStructSchema::with_flags(Vec::new(), VMStructFlags::DYNAMIC_EXTRAS),
    }
}

pub fn serialize_token_schemas(schemas: &TokenSchemas) -> Result<Vec<u8>> {
    serialize(schemas)
}

pub fn serialize_token_schemas_hex(schemas: &TokenSchemas) -> Result<String> {
    Ok(hex::encode_upper(serialize_token_schemas(schemas)?))
}

pub fn build_and_serialize_token_schemas(schemas: Option<&TokenSchemas>) -> Result<Vec<u8>> {
    let owned;
    let schemas = if let Some(schemas) = schemas {
        schemas
    } else {
        owned = prepare_standard_token_schemas(false);
        &owned
    };
    serialize_token_schemas(schemas)
}

pub fn token_schemas_from_json(data: &str) -> Result<TokenSchemas> {
    let parsed = parse_token_schemas_json(data)?;
    build_token_schemas_from_fields(&parsed.series_metadata, &parsed.rom, &parsed.ram)
}

/// Reads token schemas from JSON: three arrays of fields, `seriesMetadata`, `rom` and `ram`. A
/// field is `{ "name", "type" }`, and a Struct or Array_Struct field also has `fields`, the fields
/// of its struct in the same form.
pub fn parse_token_schemas_json(data: &str) -> Result<TokenSchemasJson> {
    let raw: Value = serde_json::from_str(data)
        .map_err(|err| PhantasmaError::Builder(format!("invalid token schema JSON: {err}")))?;
    let Some(object) = raw.as_object() else {
        return builder("token schema JSON must be an object");
    };
    Ok(TokenSchemasJson {
        series_metadata: parse_token_schema_field_array(object, "seriesMetadata")?,
        rom: parse_token_schema_field_array(object, "rom")?,
        ram: parse_token_schema_field_array(object, "ram")?,
    })
}

pub fn vm_type_from_string(value: &str) -> Result<VMType> {
    match value.trim() {
        "Dynamic" => Ok(VMType::Dynamic),
        "Array" => Ok(VMType::Array),
        "Bytes" => Ok(VMType::Bytes),
        "Struct" => Ok(VMType::Struct),
        "Int8" => Ok(VMType::Int8),
        "Int16" => Ok(VMType::Int16),
        "Int32" => Ok(VMType::Int32),
        "Int64" => Ok(VMType::Int64),
        "Int256" => Ok(VMType::Int256),
        "Bytes16" => Ok(VMType::Bytes16),
        "Bytes32" => Ok(VMType::Bytes32),
        "Bytes64" => Ok(VMType::Bytes64),
        "String" => Ok(VMType::String),
        "Array_Dynamic" | "ArrayDynamic" => Ok(VMType::ArrayDynamic),
        "Array_Bytes" | "ArrayBytes" => Ok(VMType::ArrayBytes),
        "Array_Struct" | "ArrayStruct" => Ok(VMType::ArrayStruct),
        "Array_Int8" | "ArrayInt8" => Ok(VMType::ArrayInt8),
        "Array_Int16" | "ArrayInt16" => Ok(VMType::ArrayInt16),
        "Array_Int32" | "ArrayInt32" => Ok(VMType::ArrayInt32),
        "Array_Int64" | "ArrayInt64" => Ok(VMType::ArrayInt64),
        "Array_Int256" | "ArrayInt256" => Ok(VMType::ArrayInt256),
        "Array_Bytes16" | "ArrayBytes16" => Ok(VMType::ArrayBytes16),
        "Array_Bytes32" | "ArrayBytes32" => Ok(VMType::ArrayBytes32),
        "Array_Bytes64" | "ArrayBytes64" => Ok(VMType::ArrayBytes64),
        "Array_String" | "ArrayString" => Ok(VMType::ArrayString),
        other => builder(format!("unknown VM type: {other}")),
    }
}

pub fn vm_type_name(vm_type: VMType) -> Result<&'static str> {
    Ok(match vm_type {
        VMType::Dynamic => "Dynamic",
        VMType::Array => "Array",
        VMType::Bytes => "Bytes",
        VMType::Struct => "Struct",
        VMType::Int8 => "Int8",
        VMType::Int16 => "Int16",
        VMType::Int32 => "Int32",
        VMType::Int64 => "Int64",
        VMType::Int256 => "Int256",
        VMType::Bytes16 => "Bytes16",
        VMType::Bytes32 => "Bytes32",
        VMType::Bytes64 => "Bytes64",
        VMType::String => "String",
        VMType::ArrayDynamic => "Array_Dynamic",
        VMType::ArrayBytes => "Array_Bytes",
        VMType::ArrayStruct => "Array_Struct",
        VMType::ArrayInt8 => "Array_Int8",
        VMType::ArrayInt16 => "Array_Int16",
        VMType::ArrayInt32 => "Array_Int32",
        VMType::ArrayInt64 => "Array_Int64",
        VMType::ArrayInt256 => "Array_Int256",
        VMType::ArrayBytes16 => "Array_Bytes16",
        VMType::ArrayBytes32 => "Array_Bytes32",
        VMType::ArrayBytes64 => "Array_Bytes64",
        VMType::ArrayString => "Array_String",
    })
}

pub fn verify_token_schemas(schemas: &TokenSchemas) -> Result<()> {
    assert_metadata_fields(
        &[&schemas.series_metadata, &schemas.rom],
        &standard_metadata_fields(),
    )?;
    assert_metadata_fields(&[&schemas.series_metadata], &standard_series_fields())?;
    assert_metadata_fields(&[&schemas.rom], &standard_nft_fields())?;
    Ok(())
}

pub fn build_token_schemas_from_fields(
    series_metadata: &[TokenSchemaField],
    rom: &[TokenSchemaField],
    ram: &[TokenSchemaField],
) -> Result<TokenSchemas> {
    let mut series = standard_series_fields();
    for field in series_metadata {
        series.push(named_schema_from_field(field, "seriesMetadata")?);
    }
    let mut rom_fields = standard_nft_fields();
    for field in rom {
        rom_fields.push(named_schema_from_field(field, "rom")?);
    }
    let ram_fields = ram
        .iter()
        .map(|field| named_schema_from_field(field, "ram"))
        .collect::<Result<Vec<_>>>()?;
    let schemas = TokenSchemas {
        series_metadata: VMStructSchema::new(series),
        rom: VMStructSchema::new(rom_fields),
        ram: VMStructSchema::with_flags(
            ram_fields,
            if ram.is_empty() {
                VMStructFlags::DYNAMIC_EXTRAS
            } else {
                VMStructFlags::NONE
            },
        ),
    };
    verify_token_schemas(&schemas)?;
    Ok(schemas)
}

/// Options of [`build_token_metadata_with_options`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TokenMetadataOptions {
    /// Seals the token against VM contracts at creation: the metadata gets `_sealed_c` = 1 as an
    /// Int64. A sealed token never gets a VM contract, from its owner or from governance. Only a
    /// token without a contract can be sealed, and the seal cannot be removed. The seal blocks VM
    /// contracts only. A sealed token can be minted, transferred and burned, and it can get new NFT
    /// series and NFT mints. Its other metadata fields can be changed.
    pub seal_contract: bool,
}

/// Returns the serialized metadata of a new token. `fields` must hold `name`, `icon`, `url` and
/// `description`; `icon` is a base64 data URI of a PNG, JPEG or WebP image. No key may start with
/// `_`, because the chain keeps such keys for its own settings.
pub fn build_token_metadata(fields: &[(&str, &str)]) -> Result<Vec<u8>> {
    build_token_metadata_with_options(fields, TokenMetadataOptions::default())
}

/// Returns the serialized metadata of a new token, as [`build_token_metadata`] does, with the
/// given options.
pub fn build_token_metadata_with_options(
    fields: &[(&str, &str)],
    options: TokenMetadataOptions,
) -> Result<Vec<u8>> {
    // The chain takes the seal only as the Int64 1, and these fields are strings. So the seal key is
    // refused here with a message that names the option.
    if fields
        .iter()
        .any(|(name, _)| *name == standard_meta::TOKEN_SEALED_CONTRACT)
    {
        return builder(
            "pass TokenMetadataOptions { seal_contract: true } to seal a token against contracts: _sealed_c holds the Int64 1, which a string field cannot carry",
        );
    }
    // The chain keeps the keys that start with `_` for its own settings and refuses any other such
    // key. Its settings are typed values, so a string field that starts with `_` is never a valid
    // setting.
    if let Some((name, _)) = fields.iter().find(|(name, _)| name.starts_with('_')) {
        return builder(format!(
            "{name} is reserved for the chain: string metadata fields cannot start with _"
        ));
    }
    for required in ["name", "icon", "url", "description"] {
        let Some((_, value)) = fields.iter().find(|(name, _)| *name == required) else {
            return builder(format!(
                "token metadata is missing required field: {required}"
            ));
        };
        if value.trim().is_empty() {
            return builder(format!(
                "token metadata is missing required field: {required}"
            ));
        }
    }
    let icon = fields
        .iter()
        .find(|(name, _)| *name == "icon")
        .map(|(_, value)| *value)
        .unwrap_or("");
    validate_icon_data_uri(icon)?;
    // A field name is a SmallString of at most 255 UTF-8 bytes. The checked constructor returns an
    // error for a longer name. The conversion from `&str` would panic on it.
    let mut metadata_fields = fields
        .iter()
        .map(|(name, value)| {
            Ok(VMNamedDynamicVariable::new(
                SmallString::new(*name)?,
                VMDynamicVariable::string(*value),
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    if options.seal_contract {
        metadata_fields.push(contract_seal_field());
    }
    serialize(&VMDynamicStruct::new(metadata_fields))
}

/// Returns the metadata update that seals an existing token against VM contracts, for
/// [`build_update_token_metadata_tx`]. The chain merges an update into the stored metadata, so
/// every other field keeps its value. The rules of the seal are those of
/// [`TokenMetadataOptions::seal_contract`]; a token that has a VM contract cannot be sealed.
pub fn build_contract_seal_update() -> VMDynamicStruct {
    VMDynamicStruct::new(vec![contract_seal_field()])
}

// Returns the seal in the one form the chain takes: `_sealed_c` holding the Int64 1.
fn contract_seal_field() -> VMNamedDynamicVariable {
    VMNamedDynamicVariable::new(
        standard_meta::TOKEN_SEALED_CONTRACT,
        VMDynamicVariable::int64(1),
    )
}

pub fn build_token_info(
    symbol: &str,
    max_supply: IntX,
    is_nft: bool,
    decimals: u8,
    owner: Bytes32,
    metadata: Vec<u8>,
    token_schemas: Vec<u8>,
) -> Result<TokenInfo> {
    check_token_symbol(symbol)?;
    if metadata.is_empty() {
        return builder("metadata is required for all tokens");
    }
    let flags = if is_nft {
        if !max_supply.is_8_byte_safe() {
            return builder("NFT maximum supply must fit into Int64");
        }
        if token_schemas.is_empty() {
            return builder("token schemas are required for NFTs");
        }
        TokenFlags::NON_FUNGIBLE
    } else if max_supply.0.is_zero() || !max_supply.is_8_byte_safe() {
        // An unlimited supply (zero) has no int64 bound, so the chain requires the big-fungible
        // flag for it and refuses the creation otherwise. That is the same rule as a supply past
        // int64.
        TokenFlags::BIG_FUNGIBLE
    } else {
        TokenFlags::NONE
    };
    Ok(TokenInfo {
        max_supply,
        flags,
        decimals,
        owner,
        symbol: SmallString::new(symbol)?,
        metadata,
        token_schemas,
    })
}

pub fn build_series_info(
    phantasma_series_id: impl Into<BigInt>,
    max_mint: u32,
    max_supply: u32,
    owner: Bytes32,
) -> Result<SeriesInfo> {
    let schemas = prepare_standard_token_schemas(false);
    let metadata = build_token_series_metadata(&schemas.series_metadata, phantasma_series_id, &[])?;
    Ok(SeriesInfo {
        max_mint,
        max_supply,
        owner,
        metadata,
        rom: VMStructSchema::default(),
        ram: VMStructSchema::default(),
    })
}

pub fn build_token_series_metadata(
    schema: &VMStructSchema,
    phantasma_series_id: impl Into<BigInt>,
    metadata: &[(&str, VMValue)],
) -> Result<Vec<u8>> {
    let rom = metadata_bytes(metadata, "rom")?;
    let defaults = standard_series_fields();
    let mut fields = vec![
        VMNamedDynamicVariable::new(
            STANDARD_META_ID,
            VMDynamicVariable::new(VMType::Int256, VMValue::Int256(phantasma_series_id.into())),
        ),
        VMNamedDynamicVariable::new(
            "mode",
            VMDynamicVariable::new(VMType::Int8, VMValue::Int(i64::from(!rom.is_empty()))),
        ),
        VMNamedDynamicVariable::new("rom", VMDynamicVariable::bytes(rom)),
    ];
    fields.extend(metadata_dynamic_fields_for_schema(
        schema, &defaults, metadata,
    )?);
    write_dynamic_struct_with_schema(&VMDynamicStruct::new(fields), schema)
}

pub fn build_nft_rom(
    schema: &VMStructSchema,
    phantasma_nft_id: impl Into<BigInt>,
    metadata: &[(&str, VMValue)],
) -> Result<Vec<u8>> {
    let rom = metadata_bytes(metadata, "rom")?;
    let defaults = standard_nft_fields();
    let mut fields = vec![
        VMNamedDynamicVariable::new(
            STANDARD_META_ID,
            VMDynamicVariable::new(VMType::Int256, VMValue::Int256(phantasma_nft_id.into())),
        ),
        VMNamedDynamicVariable::new("rom", VMDynamicVariable::bytes(rom)),
    ];
    fields.extend(metadata_dynamic_fields_for_schema(
        schema, &defaults, metadata,
    )?);
    write_dynamic_struct_with_schema(&VMDynamicStruct::new(fields), schema)
}

pub fn build_phantasma_nft_public_mint_schema(nft_rom_schema: &VMStructSchema) -> VMStructSchema {
    VMStructSchema {
        fields: nft_rom_schema
            .fields
            .iter()
            .filter(|field| !is_phantasma_nft_reserved_field(&field.name.0))
            .cloned()
            .collect(),
        flags: nft_rom_schema.flags,
    }
}

pub fn build_phantasma_nft_rom(
    nft_rom_schema: &VMStructSchema,
    metadata: &[(&str, VMValue)],
) -> Result<Vec<u8>> {
    if metadata.is_empty() {
        return builder("metadata is required");
    }
    for (name, _) in metadata {
        if is_phantasma_nft_reserved_field(name) {
            return builder(format!(
                "metadata field \"{name}\" is reserved for chain-owned deterministic mint fields"
            ));
        }
    }
    let public_schema = build_phantasma_nft_public_mint_schema(nft_rom_schema);
    let fields = metadata_dynamic_fields_for_schema(&public_schema, &[], metadata)?;
    write_dynamic_struct_with_schema(&VMDynamicStruct::new(fields), &public_schema)
}

/// Builds a CreateToken call. The message carries the limits given and nothing else: plan its fees
/// from the message before signing, or pass the offer in `limits`.
pub fn build_create_token_tx(
    token_info: TokenInfo,
    creator: Bytes32,
    limits: TxLimits,
) -> Result<TxMsg> {
    Ok(call_tx(
        creator,
        limits,
        TxMsgCall {
            module_id: ModuleId::Token as u32,
            method_id: TokenContractMethod::CreateToken as u32,
            args: serialize(&token_info)?,
            sections: None,
        },
    ))
}

/// Builds a CreateToken call, plans it against `config` and signs it with the creator's keys. A
/// call whose offer `options.limits` already fixes is signed as it is. See
/// [`crate::plan_and_sign_with_keys`].
pub fn build_create_token_tx_and_sign(
    token_info: TokenInfo,
    signer: &PhantasmaKeys,
    config: Option<&GasConfig>,
    options: &PlanAndSignOptions,
) -> Result<Vec<u8>> {
    let creator = bytes32_from_public_key(&signer.public_key())?;
    let msg = build_create_token_tx(token_info, creator, options.limits)?;
    plan_and_sign_with_keys(&msg, &[signer], config, options)
}

pub fn build_create_token_tx_and_sign_hex(
    token_info: TokenInfo,
    signer: &PhantasmaKeys,
    config: Option<&GasConfig>,
    options: &PlanAndSignOptions,
) -> Result<String> {
    Ok(hex::encode(build_create_token_tx_and_sign(
        token_info, signer, config, options,
    )?))
}

// The `_` keys an update may set: the chain's own settings, and `_ifr`, the inflation reset that the
// chain applies and does not store. `_brn` is not among them, because only genesis sets it.
const UPDATABLE_CHAIN_KEYS: [&str; 17] = [
    standard_meta::TOKEN_STAKING_ORG_ID,
    standard_meta::TOKEN_STAKING_ORG_THRESHOLD,
    standard_meta::TOKEN_STAKING_REWARD_TOKEN,
    standard_meta::TOKEN_STAKING_REWARD_PERIOD,
    standard_meta::TOKEN_STAKING_REWARD_MUL,
    standard_meta::TOKEN_STAKING_REWARD_DIV,
    standard_meta::TOKEN_STAKING_LOCK,
    standard_meta::TOKEN_STAKING_BOOSTER_TOKEN,
    standard_meta::TOKEN_STAKING_BOOSTER_MUL,
    standard_meta::TOKEN_STAKING_BOOSTER_DIV,
    standard_meta::TOKEN_STAKING_BOOSTER_LIMIT,
    standard_meta::TOKEN_INFLATION_PERIOD,
    standard_meta::TOKEN_INFLATION_AMOUNTS,
    standard_meta::TOKEN_INFLATION_INITIAL_BEGIN,
    standard_meta::TOKEN_INFLATION_INITIAL_END,
    standard_meta::TOKEN_INFLATION_FORCE_RESET,
    standard_meta::TOKEN_SEALED_CONTRACT,
];

/// Builds a Token.UpdateTokenMetadata call, which the token owner or governance sends to change a
/// token's metadata. The message carries the limits given and nothing else; see
/// [`build_create_token_tx`]. [`build_contract_seal_update`] returns the update that seals a token
/// against VM contracts.
///
/// The chain merges the update into the stored metadata field by field, so a field the update
/// leaves out keeps its value. A field is removed by sending it as an empty
/// [`VMType::ArrayDynamic`] value, the only form the chain reads as a removal. A
/// [`VMType::Dynamic`] value without data is stored like any other value. The keys that start with
/// `_` belong to the chain. An update may set the chain's own settings, and it may name any other
/// such key only to remove it. An update may not name `_brn` at all.
///
/// The planner has no formula for this call and prices it with the script budget, so the plan is
/// an upper bound (`exact` is false). The chain charges the transfer fee and the storage the
/// token's row grows by.
pub fn build_update_token_metadata_tx(
    token_id: u64,
    metadata: VMDynamicStruct,
    owner: Bytes32,
    limits: TxLimits,
) -> Result<TxMsg> {
    if token_id == 0 {
        return builder("token_id must be between 1 and 2^64 - 1: the chain assigns no token id 0");
    }
    if metadata.fields.is_empty() {
        return builder("a metadata update needs at least one field");
    }
    // The chain takes the seal only as the Int64 1, and a seal cannot be removed. Every field of
    // that name is checked, because a struct can hold the same name twice.
    if metadata.fields.iter().any(|field| {
        field.name.as_str() == standard_meta::TOKEN_SEALED_CONTRACT
            && *field != contract_seal_field()
    }) {
        return builder("_sealed_c must be the Int64 1: build it with build_contract_seal_update");
    }
    // Only genesis sets `_brn`, so the chain refuses an update that names it, a removal included.
    if metadata.get(standard_meta::TOKEN_PRE_BURN).is_some() {
        return builder("_brn is set at genesis only");
    }
    // The chain refuses metadata that keeps a `_` key it does not define. A token may hold such a
    // key from before the chain reserved these keys. Only an update that removes the key can then
    // succeed.
    if let Some(field) = metadata.fields.iter().find(|field| {
        let key = field.name.as_str();
        key.starts_with('_') && !UPDATABLE_CHAIN_KEYS.contains(&key) && !removes_field(&field.value)
    }) {
        return builder(format!(
            "{} is reserved for the chain: an update can only remove it",
            field.name
        ));
    }
    let args = UpdateTokenMetadataArgs { token_id, metadata };
    Ok(call_tx(
        owner,
        limits,
        TxMsgCall {
            module_id: ModuleId::Token as u32,
            method_id: TokenContractMethod::UpdateTokenMetadata as u32,
            args: serialize(&args)?,
            sections: None,
        },
    ))
}

/// Builds a Token.UpdateTokenMetadata call, plans it against `config` and signs it with the
/// owner's keys. A call whose offer `options.limits` already fixes is signed as it is. See
/// [`build_update_token_metadata_tx`] and [`crate::plan_and_sign_with_keys`].
pub fn build_update_token_metadata_tx_and_sign(
    token_id: u64,
    metadata: VMDynamicStruct,
    signer: &PhantasmaKeys,
    config: Option<&GasConfig>,
    options: &PlanAndSignOptions,
) -> Result<Vec<u8>> {
    let owner = bytes32_from_public_key(&signer.public_key())?;
    let msg = build_update_token_metadata_tx(token_id, metadata, owner, options.limits)?;
    plan_and_sign_with_keys(&msg, &[signer], config, options)
}

/// Returns the envelope of [`build_update_token_metadata_tx_and_sign`] as lowercase hex.
pub fn build_update_token_metadata_tx_and_sign_hex(
    token_id: u64,
    metadata: VMDynamicStruct,
    signer: &PhantasmaKeys,
    config: Option<&GasConfig>,
    options: &PlanAndSignOptions,
) -> Result<String> {
    Ok(hex::encode(build_update_token_metadata_tx_and_sign(
        token_id, metadata, signer, config, options,
    )?))
}

// Returns true if the value removes its field. The chain reads only an empty Array_Dynamic as a
// removal.
fn removes_field(value: &VMDynamicVariable) -> bool {
    value.vm_type == VMType::ArrayDynamic
        && matches!(&value.data, VMValue::ArrayDynamic(items) if items.is_empty())
}

/// Builds a CreateTokenSeries call with the limits given; see [`build_create_token_tx`].
pub fn build_create_token_series_tx(
    token_id: u64,
    series_info: SeriesInfo,
    creator: Bytes32,
    limits: TxLimits,
) -> Result<TxMsg> {
    let args = CreateTokenSeriesArgs {
        token_id,
        info: series_info,
    };
    Ok(call_tx(
        creator,
        limits,
        TxMsgCall {
            module_id: ModuleId::Token as u32,
            method_id: TokenContractMethod::CreateTokenSeries as u32,
            args: serialize(&args)?,
            sections: None,
        },
    ))
}

pub fn build_create_token_series_tx_and_sign(
    token_id: u64,
    series_info: SeriesInfo,
    signer: &PhantasmaKeys,
    config: Option<&GasConfig>,
    options: &PlanAndSignOptions,
) -> Result<Vec<u8>> {
    let creator = bytes32_from_public_key(&signer.public_key())?;
    let msg = build_create_token_series_tx(token_id, series_info, creator, options.limits)?;
    plan_and_sign_with_keys(&msg, &[signer], config, options)
}

pub fn build_create_token_series_tx_and_sign_hex(
    token_id: u64,
    series_info: SeriesInfo,
    signer: &PhantasmaKeys,
    config: Option<&GasConfig>,
    options: &PlanAndSignOptions,
) -> Result<String> {
    Ok(hex::encode(build_create_token_series_tx_and_sign(
        token_id,
        series_info,
        signer,
        config,
        options,
    )?))
}

/// Builds a deterministic Phantasma NFT mint of one or more instances with the limits given; see
/// [`build_create_token_tx`]. Phantasma NFTs are minted through this call only: the native
/// MintNonFungible message exists for the chain's own use, and the SDK builds no transaction for
/// it.
pub fn build_mint_phantasma_non_fungible_tx(
    token_id: u64,
    sender: Bytes32,
    receiver: Bytes32,
    tokens: Vec<PhantasmaNFTMintInfo>,
    limits: TxLimits,
) -> Result<TxMsg> {
    if tokens.is_empty() {
        return builder("MintPhantasmaNonFungible needs at least one instance");
    }
    let args = MintPhantasmaNonFungibleArgs {
        token_id,
        address: receiver,
        tokens,
    };
    Ok(call_tx(
        sender,
        limits,
        TxMsgCall {
            module_id: ModuleId::Token as u32,
            method_id: TokenContractMethod::MintPhantasmaNonFungible as u32,
            args: serialize(&args)?,
            sections: None,
        },
    ))
}

pub fn build_mint_phantasma_non_fungible_tx_and_sign(
    token_id: u64,
    signer: &PhantasmaKeys,
    receiver: Bytes32,
    tokens: Vec<PhantasmaNFTMintInfo>,
    config: Option<&GasConfig>,
    options: &PlanAndSignOptions,
) -> Result<Vec<u8>> {
    let sender = bytes32_from_public_key(&signer.public_key())?;
    let msg =
        build_mint_phantasma_non_fungible_tx(token_id, sender, receiver, tokens, options.limits)?;
    plan_and_sign_with_keys(&msg, &[signer], config, options)
}

pub fn build_mint_phantasma_non_fungible_tx_and_sign_hex(
    token_id: u64,
    signer: &PhantasmaKeys,
    receiver: Bytes32,
    tokens: Vec<PhantasmaNFTMintInfo>,
    config: Option<&GasConfig>,
    options: &PlanAndSignOptions,
) -> Result<String> {
    Ok(hex::encode(build_mint_phantasma_non_fungible_tx_and_sign(
        token_id, signer, receiver, tokens, config, options,
    )?))
}

pub fn build_mint_phantasma_non_fungible_single_tx(
    token_id: u64,
    phantasma_series_id: impl Into<BigInt>,
    sender: Bytes32,
    receiver: Bytes32,
    public_rom: Vec<u8>,
    ram: Vec<u8>,
    limits: TxLimits,
) -> Result<TxMsg> {
    build_mint_phantasma_non_fungible_tx(
        token_id,
        sender,
        receiver,
        vec![PhantasmaNFTMintInfo {
            phantasma_series_id: IntX(phantasma_series_id.into()),
            rom: public_rom,
            ram,
        }],
        limits,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn build_mint_phantasma_non_fungible_single_tx_and_sign(
    token_id: u64,
    phantasma_series_id: impl Into<BigInt>,
    signer: &PhantasmaKeys,
    receiver: Bytes32,
    public_rom: Vec<u8>,
    ram: Vec<u8>,
    config: Option<&GasConfig>,
    options: &PlanAndSignOptions,
) -> Result<Vec<u8>> {
    let sender = bytes32_from_public_key(&signer.public_key())?;
    let msg = build_mint_phantasma_non_fungible_single_tx(
        token_id,
        phantasma_series_id,
        sender,
        receiver,
        public_rom,
        ram,
        options.limits,
    )?;
    plan_and_sign_with_keys(&msg, &[signer], config, options)
}

#[allow(clippy::too_many_arguments)]
pub fn build_mint_phantasma_non_fungible_single_tx_and_sign_hex(
    token_id: u64,
    phantasma_series_id: impl Into<BigInt>,
    signer: &PhantasmaKeys,
    receiver: Bytes32,
    public_rom: Vec<u8>,
    ram: Vec<u8>,
    config: Option<&GasConfig>,
    options: &PlanAndSignOptions,
) -> Result<String> {
    Ok(hex::encode(
        build_mint_phantasma_non_fungible_single_tx_and_sign(
            token_id,
            phantasma_series_id,
            signer,
            receiver,
            public_rom,
            ram,
            config,
            options,
        )?,
    ))
}

fn call_tx(gas_from: Bytes32, limits: TxLimits, call: TxMsgCall) -> TxMsg {
    apply_tx_limits(
        TxMsg {
            tx_type: TxType::Call,
            expiry: 0,
            max_gas: 0,
            max_data: 0,
            gas_from,
            payload: SmallString::default(),
            msg: TxPayload::Call(call),
        },
        limits,
    )
}

/// Produces one witness of a Carbon transaction: keys held in memory, a hardware wallet, a remote
/// signing service. Every signer signs the same serialized message, and the SDK pairs each one
/// with the envelope slot its public key owns. [`PhantasmaKeys`] implements it for in-memory keys.
#[async_trait]
pub trait TxSigner: Send + Sync {
    /// The 32-byte Ed25519 public key that becomes the witness address.
    fn public_key(&self) -> [u8; PUBLIC_KEY_LENGTH];
    /// The raw 64-byte Ed25519 signature of the serialized message.
    async fn sign_message(&self, message: &[u8]) -> Result<[u8; SIGNATURE_LENGTH]>;
}

#[async_trait]
impl TxSigner for PhantasmaKeys {
    fn public_key(&self) -> [u8; PUBLIC_KEY_LENGTH] {
        PhantasmaKeys::public_key(self)
    }

    async fn sign_message(&self, message: &[u8]) -> Result<[u8; SIGNATURE_LENGTH]> {
        Ok(*self.sign(message).data())
    }
}

/// Signs a single-witness message with in-memory keys. See [`sign_tx_msg_with_keys`] for every
/// transaction type.
pub fn sign_tx_msg(msg: &TxMsg, keys: &PhantasmaKeys) -> Result<SignedTxMsg> {
    sign_tx_msg_with_keys(msg, &[keys])
}

pub fn sign_and_serialize_tx_msg(msg: &TxMsg, keys: &PhantasmaKeys) -> Result<Vec<u8>> {
    serialize(&sign_tx_msg(msg, keys)?)
}

pub fn sign_and_serialize_tx_msg_hex(msg: &TxMsg, keys: &PhantasmaKeys) -> Result<String> {
    Ok(hex::encode(sign_and_serialize_tx_msg(msg, keys)?))
}

/// Signs a message with in-memory keys, one per witness the message needs. Works for every
/// transaction type: a gas-payer transfer takes the gas payer's and the owner's keys in any order,
/// a Call takes the keys of every witness the contract will check, in the order they are to appear.
pub fn sign_tx_msg_with_keys(msg: &TxMsg, keys: &[&PhantasmaKeys]) -> Result<SignedTxMsg> {
    assert_signable(msg)?;
    let addresses = keys
        .iter()
        .map(|key| bytes32_from_public_key(&key.public_key()))
        .collect::<Result<Vec<_>>>()?;
    let slots = witness_slots(msg, &addresses)?;
    let message = serialize(msg)?;
    let signatures: Vec<Bytes64> = keys
        .iter()
        .map(|key| Bytes64(*key.sign(&message).data()))
        .collect();
    Ok(SignedTxMsg {
        msg: msg.clone(),
        witnesses: slots
            .into_iter()
            .map(|(address, signer)| Witness {
                address,
                signature: signatures[signer],
            })
            .collect(),
    })
}

pub fn sign_and_serialize_tx_msg_with_keys(
    msg: &TxMsg,
    keys: &[&PhantasmaKeys],
) -> Result<Vec<u8>> {
    serialize(&sign_tx_msg_with_keys(msg, keys)?)
}

/// Signs a message with any [`TxSigner`]s, one per witness. A signer can hold keys, drive a
/// hardware wallet or call a remote service. Every signer signs the same serialized message.
///
/// One account can fill two witness slots, when it pays the gas and owns the tokens. Such a signer
/// is asked once and its signature is reused.
pub async fn sign_tx_msg_with(msg: &TxMsg, signers: &[&dyn TxSigner]) -> Result<SignedTxMsg> {
    assert_signable(msg)?;
    let addresses = signers
        .iter()
        .map(|signer| bytes32_from_public_key(&signer.public_key()))
        .collect::<Result<Vec<_>>>()?;
    let slots = witness_slots(msg, &addresses)?;
    let message = serialize(msg)?;
    let mut signatures: Vec<Option<Bytes64>> = vec![None; signers.len()];
    let mut witnesses = Vec::with_capacity(slots.len());
    for (address, signer) in slots {
        if signatures[signer].is_none() {
            signatures[signer] = Some(Bytes64(signers[signer].sign_message(&message).await?));
        }
        witnesses.push(Witness {
            address,
            signature: signatures[signer].expect("signed above"),
        });
    }
    Ok(SignedTxMsg {
        msg: msg.clone(),
        witnesses,
    })
}

pub async fn sign_and_serialize_tx_msg_with(
    msg: &TxMsg,
    signers: &[&dyn TxSigner],
) -> Result<Vec<u8>> {
    serialize(&sign_tx_msg_with(msg, signers).await?)
}

// Refuses, before anything is signed, a message the chain is certain to refuse.
fn assert_signable(msg: &TxMsg) -> Result<()> {
    // A zero gas offer is never admissible, so it marks a message that was built but not planned.
    // Plan with `PhantasmaRpc::fees` / `plan_fees`, or set `max_gas` deliberately.
    if msg.max_gas == 0 {
        return builder(
            "transaction has no gas offer: plan its fees or set max_gas before signing",
        );
    }
    // A native fungible transfer carries its amount as a u64, and the chain reads it as a signed
    // 64-bit value that must be above zero. Zero, and an amount of 2^63 or more, fail on chain for
    // every fungible token, big-fungible ones included, and the failed transaction is billed. A
    // larger amount needs a `Token.TransferFungible` module call or a script transfer.
    let amount = match (&msg.tx_type, &msg.msg) {
        (TxType::TransferFungible, TxPayload::TransferFungible(body)) => Some(body.amount),
        (TxType::TransferFungibleGasPayer, TxPayload::TransferFungibleGasPayer(body)) => {
            Some(body.amount)
        }
        _ => None,
    };
    if let Some(amount) = amount {
        if amount == 0 {
            return builder("transfer amount must be above zero for a native transfer");
        }
        if amount > i64::MAX as u64 {
            return builder(format!(
                "transfer amount {amount} is above the int64 maximum the chain accepts in a native transfer"
            ));
        }
    }
    Ok(())
}

// Pairs every witness slot of the envelope with the signer (by index) that owns its address. For
// the types whose witness set the node fixes (native transfers, mints, burns and their gas-payer
// variants) the slots come in envelope order regardless of how the signers were passed, and the
// signer set must match the required addresses exactly. A missing owner key or a stray extra key is
// a caller mistake, and the node would reject it later at a cost. For the witness-array types the
// caller's order is the envelope order, and the gas payer must be among them.
fn witness_slots(msg: &TxMsg, addresses: &[Bytes32]) -> Result<Vec<(Bytes32, usize)>> {
    let Some(required) = required_witnesses(msg) else {
        if addresses.is_empty() {
            return builder(format!(
                "{:?} transactions need at least one witness",
                msg.tx_type
            ));
        }
        if !addresses.contains(&msg.gas_from) {
            return builder(format!(
                "the gas payer {} must be one of the witnesses",
                msg.gas_from
            ));
        }
        return Ok(addresses
            .iter()
            .enumerate()
            .map(|(index, address)| (*address, index))
            .collect());
    };
    if required.is_empty() {
        if !addresses.is_empty() {
            return builder(format!("{:?} transactions carry no witnesses", msg.tx_type));
        }
        return Ok(Vec::new());
    }
    let mut slots = Vec::with_capacity(required.len());
    for address in &required {
        let Some(index) = addresses.iter().position(|candidate| candidate == address) else {
            return builder(format!("no signer for witness {address}"));
        };
        slots.push((*address, index));
    }
    for address in addresses {
        if !required.contains(address) {
            return builder(format!(
                "signer {address} is not a witness of this transaction"
            ));
        }
    }
    Ok(slots)
}

pub fn get_nft_address(carbon_token_id: u64, instance_id: u64) -> Bytes32 {
    let mut address = [0u8; 32];
    address[15] = 1;
    address[16..24].copy_from_slice(&carbon_token_id.to_le_bytes());
    address[24..32].copy_from_slice(&instance_id.to_le_bytes());
    Bytes32(address)
}

/// Splits a Carbon NFT address into the token id and instance id it was derived from. It does not
/// check the address form; see [`is_nft_address`].
pub fn unpack_nft_address(address: &Bytes32) -> (u64, u64) {
    let mut token_id = [0u8; 8];
    token_id.copy_from_slice(&address.0[16..24]);
    let mut instance_id = [0u8; 8];
    instance_id.copy_from_slice(&address.0[24..32]);
    (
        u64::from_le_bytes(token_id),
        u64::from_le_bytes(instance_id),
    )
}

/// Whether a 32-byte address is an NFT-derived address. Every minted instance owns such an address,
/// and assets infused into that NFT are sent to it.
///
/// The test is syntactic and is the one the chain applies: fifteen zero bytes, a 0x01 marker, then a
/// nonzero token id and a nonzero instance id. `plan_fees` uses it to price the recipient's owner
/// lookup.
pub fn is_nft_address(address: &Bytes32) -> bool {
    if address.0[15] != 1 || address.0[..15].iter().any(|byte| *byte != 0) {
        return false;
    }
    let (token_id, instance_id) = unpack_nft_address(address);
    token_id != 0 && instance_id != 0
}

pub fn unpack_nft_instance_id(instance_id: u64) -> (u32, u32) {
    (
        (instance_id & 0xFFFF_FFFF) as u32,
        ((instance_id >> 32) & 0xFFFF_FFFF) as u32,
    )
}

pub fn parse_create_token_result(result_hex: &str) -> Result<u64> {
    let data = decode_hex(result_hex)?;
    let mut reader = CarbonReader::new(&data);
    let value = reader.read8u()?;
    reader.assert_eof()?;
    Ok(value)
}

pub fn parse_create_token_series_result(result_hex: &str) -> Result<u32> {
    let data = decode_hex(result_hex)?;
    let mut reader = CarbonReader::new(&data);
    let value = reader.read4u()?;
    reader.assert_eof()?;
    Ok(value)
}

pub fn parse_mint_non_fungible_result(
    carbon_token_id: u64,
    result_hex: &str,
) -> Result<Vec<Bytes32>> {
    let data = decode_hex(result_hex)?;
    let mut reader = CarbonReader::new(&data);
    let count = reader.read_length_for(8)?;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(get_nft_address(carbon_token_id, reader.read8u()?));
    }
    reader.assert_eof()?;
    Ok(out)
}

pub fn parse_mint_phantasma_non_fungible_result(
    result_hex: &str,
) -> Result<Vec<PhantasmaNFTMintResult>> {
    let data = decode_hex(result_hex)?;
    let mut reader = CarbonReader::new(&data);
    let count = reader.read_length_for(40)?;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(PhantasmaNFTMintResult::read_carbon(&mut reader)?);
    }
    reader.assert_eof()?;
    Ok(out)
}

pub fn check_token_symbol(symbol: &str) -> Result<()> {
    if symbol.is_empty() {
        return builder("token symbol must not be empty");
    }
    if symbol.len() > 255 {
        return builder("token symbol exceeds 255 UTF-8 bytes");
    }
    if !symbol.bytes().all(|byte| byte.is_ascii_uppercase()) {
        return builder("token symbol must contain only uppercase ASCII letters A-Z");
    }
    Ok(())
}

fn standard_series_fields() -> Vec<VMNamedVariableSchema> {
    vec![
        VMNamedVariableSchema::new(STANDARD_META_ID, VMType::Int256),
        VMNamedVariableSchema::new("mode", VMType::Int8),
        VMNamedVariableSchema::new("rom", VMType::Bytes),
    ]
}

fn standard_nft_fields() -> Vec<VMNamedVariableSchema> {
    vec![
        VMNamedVariableSchema::new(STANDARD_META_ID, VMType::Int256),
        VMNamedVariableSchema::new("rom", VMType::Bytes),
    ]
}

fn standard_metadata_fields() -> Vec<VMNamedVariableSchema> {
    vec![
        VMNamedVariableSchema::new("name", VMType::String),
        VMNamedVariableSchema::new("description", VMType::String),
        VMNamedVariableSchema::new("imageURL", VMType::String),
        VMNamedVariableSchema::new("infoURL", VMType::String),
        VMNamedVariableSchema::new("royalties", VMType::Int32),
    ]
}

fn assert_metadata_fields(
    schemas: &[&VMStructSchema],
    fields: &[VMNamedVariableSchema],
) -> Result<()> {
    // Required metadata fields may live in either series metadata or ROM,
    // depending on whether the token shares metadata at series level. Field
    // names are case-sensitive on-chain, so case-only matches are errors.
    for expected in fields {
        let mut case_mismatch = false;
        let mut found = false;
        for schema in schemas {
            for actual in &schema.fields {
                if actual.name == expected.name {
                    if actual.schema.vm_type != expected.schema.vm_type {
                        return builder(format!("type mismatch for {} field", expected.name.0));
                    }
                    found = true;
                    case_mismatch = false;
                    break;
                }
                if actual.name.0.eq_ignore_ascii_case(&expected.name.0) {
                    case_mismatch = true;
                }
            }
            if found {
                break;
            }
        }
        if !found {
            if case_mismatch {
                return builder(format!("case mismatch for {} field", expected.name.0));
            }
            return builder(format!(
                "mandatory metadata field not found: {}",
                expected.name.0
            ));
        }
    }
    Ok(())
}

fn parse_token_schema_field_array(
    raw: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<Vec<TokenSchemaField>> {
    let Some(items) = raw.get(key).and_then(Value::as_array) else {
        return builder(format!("{key} must be an array"));
    };
    items
        .iter()
        .map(|item| parse_token_schema_field(item, key))
        .collect()
}

// Reads one field of a token schema. `path` names the list the field stands in, for the error
// messages: the list's key, then `.name` for each struct field around it.
fn parse_token_schema_field(item: &Value, path: &str) -> Result<TokenSchemaField> {
    let Some(object) = item.as_object() else {
        return builder(format!("{path} field must be an object"));
    };
    let Some(name) = object.get("name").and_then(Value::as_str) else {
        return builder(format!("{path} field name must be string"));
    };
    let Some(raw_type) = object.get("type").and_then(Value::as_str) else {
        return builder(format!("{path} field type must be string"));
    };
    let vm_type = vm_type_from_string(raw_type)?;
    let field_path = format!("{path}.{name}");
    let type_name = vm_type_name(vm_type)?;
    // The chain keeps the schema of a struct inside the schema of a Struct or Array_Struct field,
    // and writes the field's values by it. So such a field cannot be built without its fields.
    if !matches!(vm_type, VMType::Struct | VMType::ArrayStruct) {
        if object.contains_key("fields") {
            return builder(format!(
                "{field_path} has the type {type_name} and cannot have fields"
            ));
        }
        return Ok(TokenSchemaField::new(name, vm_type));
    }
    let Some(children) = object.get("fields").and_then(Value::as_array) else {
        return builder(format!(
            "{field_path} has the type {type_name} and needs a fields array"
        ));
    };
    if children.is_empty() {
        return builder(format!(
            "{field_path} has the type {type_name} and needs at least one field"
        ));
    }
    let fields = children
        .iter()
        .map(|child| parse_token_schema_field(child, &field_path))
        .collect::<Result<Vec<_>>>()?;
    Ok(TokenSchemaField::with_fields(name, vm_type, fields))
}

// Returns the schema of one field. A Struct or Array_Struct field gets the schema of its struct,
// without flags. path is used in the error messages. It is the key of the field list, followed by the
// names of the struct fields that contain this field, for example rom.stats.
fn named_schema_from_field(field: &TokenSchemaField, path: &str) -> Result<VMNamedVariableSchema> {
    // The checked constructor returns an error for a name over 255 UTF-8 bytes. The conversion from
    // `&str` would panic on it.
    let name = SmallString::new(field.name.as_str())?;
    let field_path = format!("{path}.{}", field.name);
    let type_name = vm_type_name(field.vm_type)?;
    // The token schemas store a struct schema for each Struct and Array_Struct field. The chain
    // reads the values of such a field by that struct schema. A field without fields would get a
    // struct schema without fields, and the chain would read every value of it as an empty struct.
    // So such a field is refused, as the JSON reader refuses it. A field of another type has no
    // struct schema, so it must not have fields.
    if !matches!(field.vm_type, VMType::Struct | VMType::ArrayStruct) {
        if !field.fields.is_empty() {
            return builder(format!(
                "{field_path} has the type {type_name} and cannot have fields"
            ));
        }
        let schema = VMVariableSchema::new(field.vm_type);
        return Ok(VMNamedVariableSchema { name, schema });
    }
    if field.fields.is_empty() {
        return builder(format!(
            "{field_path} has the type {type_name} and needs at least one field"
        ));
    }
    let fields = field
        .fields
        .iter()
        .map(|child| named_schema_from_field(child, &field_path))
        .collect::<Result<Vec<_>>>()?;
    let schema = VMVariableSchema::with_struct(field.vm_type, VMStructSchema::new(fields));
    Ok(VMNamedVariableSchema { name, schema })
}

fn is_phantasma_nft_reserved_field(name: &str) -> bool {
    name.eq_ignore_ascii_case(STANDARD_META_ID) || name.eq_ignore_ascii_case("rom")
}

fn metadata_bytes(metadata: &[(&str, VMValue)], name: &str) -> Result<Vec<u8>> {
    match find_metadata_value(metadata, name)? {
        Some(value) => coerce_metadata_bytes(name, value),
        None => Ok(Vec::new()),
    }
}

fn metadata_dynamic_fields_for_schema(
    schema: &VMStructSchema,
    defaults: &[VMNamedVariableSchema],
    metadata: &[(&str, VMValue)],
) -> Result<Vec<VMNamedDynamicVariable>> {
    // Builders accept caller metadata only for fields declared by the schema.
    // Missing custom fields are rejected here rather than silently materialized
    // as zero values, because these bytes are later consumed by VM contracts.
    let mut out = Vec::new();
    for field_schema in &schema.fields {
        let name = field_schema.name.0.as_str();
        if defaults.iter().any(|field| field.name.0 == name) {
            continue;
        }
        let Some(value) = find_metadata_value(metadata, name)? else {
            return builder(format!("metadata field \"{name}\" is mandatory"));
        };
        out.push(VMNamedDynamicVariable::new(
            field_schema.name.clone(),
            VMDynamicVariable::new(
                field_schema.schema.vm_type,
                coerce_metadata_value(name, &field_schema.schema, value)?,
            ),
        ));
    }
    Ok(out)
}

fn find_metadata_value<'a>(
    metadata: &'a [(&str, VMValue)],
    name: &str,
) -> Result<Option<&'a VMValue>> {
    for (key, value) in metadata {
        if *key == name {
            return Ok(Some(value));
        }
    }
    for (key, _) in metadata {
        if key.eq_ignore_ascii_case(name) {
            return builder(format!(
                "metadata field \"{name}\" provided in incorrect case as \"{key}\""
            ));
        }
    }
    Ok(None)
}

fn coerce_metadata_value(
    name: &str,
    schema: &VMVariableSchema,
    value: &VMValue,
) -> Result<VMValue> {
    // Coercion is intentionally narrow: bytes may be real bytes or hex strings,
    // integer widths accept their unsigned two's-complement input range, Int64
    // and Int256 also take strings of decimal digits, a Dynamic field takes a
    // typed value, and nested structures must match the declared schema exactly.
    Ok(match schema.vm_type {
        VMType::Bytes => VMValue::Bytes(coerce_metadata_bytes(name, value)?),
        VMType::String => VMValue::String(coerce_metadata_string(name, value)?),
        VMType::Int8 | VMType::Int16 | VMType::Int32 => VMValue::Int(
            coerce_metadata_integer_for_type(name, schema.vm_type, metadata_integer(name, value)?)?,
        ),
        VMType::Int64 => VMValue::Int(coerce_metadata_int64(name, value)?),
        VMType::Int256 => VMValue::Int256(coerce_metadata_int256(name, value)?),
        VMType::Bytes16 => VMValue::Bytes16(coerce_metadata_fixed_bytes16(name, value)?),
        VMType::Bytes32 => VMValue::Bytes32(coerce_metadata_fixed_bytes32(name, value)?),
        VMType::Bytes64 => VMValue::Bytes64(coerce_metadata_fixed_bytes64(name, value)?),
        VMType::Struct => {
            let struct_def = schema.struct_def.as_ref().ok_or_else(|| {
                PhantasmaError::Builder(format!(
                    "metadata field \"{name}\" is missing struct schema"
                ))
            })?;
            let VMValue::Struct(value) = value else {
                return builder(format!("metadata field \"{name}\" must be a struct"));
            };
            VMValue::Struct(coerce_metadata_struct(name, struct_def, value)?)
        }
        VMType::ArrayStruct => {
            let struct_def = schema.struct_def.as_ref().ok_or_else(|| {
                PhantasmaError::Builder(format!(
                    "metadata field \"{name}\" is missing a struct schema"
                ))
            })?;
            let VMValue::ArrayStruct(value) = value else {
                return builder(format!(
                    "metadata field \"{name}\" must be provided as a struct array"
                ));
            };
            let structs = value
                .structs
                .iter()
                .enumerate()
                .map(|(index, item)| {
                    coerce_metadata_struct(&format!("{name}[{index}]"), struct_def, item)
                })
                .collect::<Result<Vec<_>>>()?;
            VMValue::ArrayStruct(VMStructArray {
                schema: value.schema.clone(),
                structs,
            })
        }
        VMType::ArrayDynamic => match value {
            // The SDK's own VM dynamic variables are written as they are.
            VMValue::ArrayDynamic(value) => VMValue::ArrayDynamic(value.clone()),
            VMValue::ArrayMetadataDynamic(values) => VMValue::ArrayDynamic(
                values
                    .iter()
                    .enumerate()
                    .map(|(index, value)| {
                        coerce_metadata_dynamic_value(&format!("{name}[{index}]"), value)
                    })
                    .collect::<Result<_>>()?,
            ),
            _ => {
                return builder(format!(
                    "metadata field \"{name}\" is Array_Dynamic and must be given as a list of MetadataDynamicValue"
                ));
            }
        },
        VMType::ArrayBytes => match value {
            VMValue::ArrayBytes(value) => VMValue::ArrayBytes(value.clone()),
            _ => {
                return builder(format!(
                    "metadata field \"{name}\" must be a byte array array"
                ))
            }
        },
        VMType::ArrayInt8 => match value {
            VMValue::ArrayInt8(value) => VMValue::ArrayInt8(value.clone()),
            _ => return builder(format!("metadata field \"{name}\" must be an int8 array")),
        },
        VMType::ArrayInt16 => match value {
            VMValue::ArrayInt16(value) => VMValue::ArrayInt16(value.clone()),
            _ => return builder(format!("metadata field \"{name}\" must be an int16 array")),
        },
        VMType::ArrayInt32 => match value {
            VMValue::ArrayInt32(value) => VMValue::ArrayInt32(value.clone()),
            _ => return builder(format!("metadata field \"{name}\" must be an int32 array")),
        },
        VMType::ArrayInt64 => match value {
            VMValue::ArrayInt64(value) => VMValue::ArrayInt64(value.clone()),
            VMValue::ArrayString(items) => VMValue::ArrayInt64(
                items
                    .iter()
                    .enumerate()
                    .map(|(index, item)| {
                        coerce_metadata_int64(
                            &format!("{name}[{index}]"),
                            &VMValue::String(item.clone()),
                        )
                    })
                    .collect::<Result<_>>()?,
            ),
            _ => return builder(format!("metadata field \"{name}\" must be an int64 array")),
        },
        VMType::ArrayInt256 => match value {
            VMValue::ArrayInt256(value) => {
                for item in value {
                    validate_int256(name, item)?;
                }
                VMValue::ArrayInt256(value.clone())
            }
            VMValue::ArrayString(items) => VMValue::ArrayInt256(
                items
                    .iter()
                    .enumerate()
                    .map(|(index, item)| {
                        coerce_metadata_int256(
                            &format!("{name}[{index}]"),
                            &VMValue::String(item.clone()),
                        )
                    })
                    .collect::<Result<_>>()?,
            ),
            _ => return builder(format!("metadata field \"{name}\" must be an int256 array")),
        },
        VMType::ArrayBytes16 => match value {
            VMValue::ArrayBytes16(value) => VMValue::ArrayBytes16(value.clone()),
            _ => return builder(format!("metadata field \"{name}\" must be a bytes16 array")),
        },
        VMType::ArrayBytes32 => match value {
            VMValue::ArrayBytes32(value) => VMValue::ArrayBytes32(value.clone()),
            _ => return builder(format!("metadata field \"{name}\" must be a bytes32 array")),
        },
        VMType::ArrayBytes64 => match value {
            VMValue::ArrayBytes64(value) => VMValue::ArrayBytes64(value.clone()),
            _ => return builder(format!("metadata field \"{name}\" must be a bytes64 array")),
        },
        VMType::ArrayString => match value {
            VMValue::ArrayString(value) => {
                for (index, item) in value.iter().enumerate() {
                    if item.trim().is_empty() {
                        return builder(format!("metadata field \"{name}[{index}]\" is mandatory"));
                    }
                }
                VMValue::ArrayString(value.clone())
            }
            _ => return builder(format!("metadata field \"{name}\" must be a string array")),
        },
        VMType::Dynamic => match value {
            // The SDK's own VM dynamic variable is written as it is.
            VMValue::Dynamic(value) => VMValue::Dynamic(value.clone()),
            VMValue::MetadataDynamic(value) => {
                VMValue::Dynamic(Box::new(coerce_metadata_dynamic_value(name, value)?))
            }
            _ => {
                return builder(format!(
                    "metadata field \"{name}\" is Dynamic and must be given as a MetadataDynamicValue"
                ));
            }
        },
        VMType::Array => return serialization("unsupported VM dynamic type: Array"),
    })
}

// Returns the struct of a Struct field, or one struct of an Array_Struct field, with each child
// converted by its schema and typed as the schema says. The children keep the caller's order. Every
// child the schema names must be present, and a child the schema does not name is refused.
fn coerce_metadata_struct(
    parent_name: &str,
    schema: &VMStructSchema,
    value: &VMDynamicStruct,
) -> Result<VMDynamicStruct> {
    // The writer takes each child's data as it is and writes it as the schema's type. Data of
    // another form is written as the type's empty or zero value, so a child given as a hex string
    // for Bytes would be written empty. The struct is therefore rebuilt from the converted values.
    let mut converted = Vec::with_capacity(schema.fields.len());
    for field_schema in &schema.fields {
        let name = field_schema.name.0.as_str();
        let Some(given) = find_struct_field(value, name)? else {
            return builder(format!("metadata field \"{name}\" is mandatory"));
        };
        converted.push(VMNamedDynamicVariable::new(
            field_schema.name.clone(),
            VMDynamicVariable::new(
                field_schema.schema.vm_type,
                coerce_metadata_value(name, &field_schema.schema, &given.data)?,
            ),
        ));
    }
    // Each child the schema names has a converted child of that name now, so a caller field
    // without one is a child the schema does not name.
    let mut fields = Vec::with_capacity(value.fields.len());
    for field in &value.fields {
        let Some(child) = converted.iter().find(|child| child.name == field.name) else {
            return builder(format!(
                "metadata field \"{parent_name}\" received unknown property \"{}\"",
                field.name.0
            ));
        };
        fields.push(child.clone());
    }
    Ok(VMDynamicStruct { fields })
}

// Returns the VM variable a Dynamic field stores for a typed value, converted for its own type.
fn coerce_metadata_dynamic_value(
    name: &str,
    value: &MetadataDynamicValue,
) -> Result<VMDynamicVariable> {
    // A Dynamic value is written with its own type and without a schema. A MetadataDynamicValue
    // names one type, so it cannot give the types of the fields of a Struct or Array_Struct. It
    // takes no Dynamic or Array_Dynamic value either, because no use is known for typed values
    // nested in a typed value. Array has the code of Array_Dynamic. So a Dynamic value holds a
    // scalar or an array of scalars.
    if matches!(
        value.vm_type,
        VMType::Dynamic
            | VMType::ArrayDynamic
            | VMType::Array
            | VMType::Struct
            | VMType::ArrayStruct
    ) {
        return builder(format!(
            "metadata field \"{name}\" cannot hold a Dynamic value of type {}",
            vm_type_name(value.vm_type)?
        ));
    }
    Ok(VMDynamicVariable::new(
        value.vm_type,
        coerce_metadata_value(name, &VMVariableSchema::new(value.vm_type), &value.value)?,
    ))
}

fn find_struct_field<'a>(
    structure: &'a VMDynamicStruct,
    name: &str,
) -> Result<Option<&'a VMDynamicVariable>> {
    for field in &structure.fields {
        if field.name.0 == name {
            return Ok(Some(&field.value));
        }
    }
    for field in &structure.fields {
        if field.name.0.eq_ignore_ascii_case(name) {
            return builder(format!(
                "metadata field \"{name}\" provided in incorrect case as \"{}\"",
                field.name.0
            ));
        }
    }
    Ok(None)
}

fn coerce_metadata_bytes(name: &str, value: &VMValue) -> Result<Vec<u8>> {
    match value {
        VMValue::Bytes(value) => Ok(value.clone()),
        VMValue::String(value) => decode_metadata_hex(name, value),
        _ => builder(format!(
            "metadata field \"{name}\" must be a byte array or hex string"
        )),
    }
}

fn coerce_metadata_string(name: &str, value: &VMValue) -> Result<String> {
    let VMValue::String(value) = value else {
        return builder(format!("metadata field \"{name}\" must be a string"));
    };
    if value.trim().is_empty() {
        return builder(format!("metadata field \"{name}\" is mandatory"));
    }
    Ok(value.clone())
}

fn coerce_metadata_fixed_bytes16(name: &str, value: &VMValue) -> Result<Bytes16> {
    match value {
        VMValue::Bytes16(value) => Ok(*value),
        _ => Bytes16::try_from_slice(&coerce_metadata_bytes(name, value)?).map_err(|_| {
            PhantasmaError::Builder(format!(
                "metadata field \"{name}\" must be exactly 16 bytes"
            ))
        }),
    }
}

fn coerce_metadata_fixed_bytes32(name: &str, value: &VMValue) -> Result<Bytes32> {
    match value {
        VMValue::Bytes32(value) => Ok(*value),
        _ => Bytes32::try_from_slice(&coerce_metadata_bytes(name, value)?).map_err(|_| {
            PhantasmaError::Builder(format!(
                "metadata field \"{name}\" must be exactly 32 bytes"
            ))
        }),
    }
}

fn coerce_metadata_fixed_bytes64(name: &str, value: &VMValue) -> Result<Bytes64> {
    match value {
        VMValue::Bytes64(value) => Ok(*value),
        _ => Bytes64::try_from_slice(&coerce_metadata_bytes(name, value)?).map_err(|_| {
            PhantasmaError::Builder(format!(
                "metadata field \"{name}\" must be exactly 64 bytes"
            ))
        }),
    }
}

// Returns the Int64 a metadata value stands for. The value is a number or a string of decimal
// digits, in the signed range or in the unsigned range, which is written as its two's complement.
fn coerce_metadata_int64(name: &str, value: &VMValue) -> Result<i64> {
    let number = metadata_number(name, value)?;
    coerce_metadata_integer_for_type(name, VMType::Int64, metadata_integer(name, &number)?)
}

// Returns the Int256 a metadata value stands for. The value is a number or a string of decimal
// digits, in the signed range or in the unsigned range.
fn coerce_metadata_int256(name: &str, value: &VMValue) -> Result<BigInt> {
    let number = metadata_bigint(name, &metadata_number(name, value)?)?;
    validate_int256(name, &number)?;
    Ok(number)
}

// Returns a number given for an Int64 or Int256 field as it is, and a string of decimal digits as
// the Int256 it stands for, so that it takes the range checks of a number. The string form takes
// values that arrive as text: a JSON number above 2^53 - 1 loses digits in JavaScript, so such
// numbers are often written as strings.
fn metadata_number(name: &str, value: &VMValue) -> Result<VMValue> {
    let digits = match value {
        VMValue::Int(_) | VMValue::Int256(_) => return Ok(value.clone()),
        VMValue::String(text) if is_decimal_integer(text) => text.parse::<BigInt>().ok(),
        _ => None,
    };
    digits.map(VMValue::Int256).ok_or_else(|| {
        PhantasmaError::Builder(format!(
            "metadata field \"{name}\" must be an integer or a string of decimal digits"
        ))
    })
}

// Returns true if the whole text is decimal digits with an optional leading minus: no space, no
// plus sign, no hex prefix and no line break.
fn is_decimal_integer(text: &str) -> bool {
    let digits = text.strip_prefix('-').unwrap_or(text);
    !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
}

fn metadata_integer(name: &str, value: &VMValue) -> Result<i128> {
    match value {
        VMValue::Int(value) => Ok(i128::from(*value)),
        VMValue::Int256(value) => value.to_i128().ok_or_else(|| {
            PhantasmaError::Builder(format!("metadata field \"{name}\" must be an integer"))
        }),
        _ => builder(format!("metadata field \"{name}\" must be an integer")),
    }
}

fn metadata_bigint(name: &str, value: &VMValue) -> Result<BigInt> {
    match value {
        VMValue::Int(value) => Ok(BigInt::from(*value)),
        VMValue::Int256(value) => Ok(value.clone()),
        _ => builder(format!("metadata field \"{name}\" must be an integer")),
    }
}

fn coerce_metadata_integer_for_type(name: &str, vm_type: VMType, value: i128) -> Result<i64> {
    let bit_width = match vm_type {
        VMType::Int8 => 8,
        VMType::Int16 => 16,
        VMType::Int32 => 32,
        VMType::Int64 => 64,
        _ => unreachable!("integer VM type"),
    };
    let signed_min = -(1i128 << (bit_width - 1));
    let signed_max = (1i128 << (bit_width - 1)) - 1;
    let unsigned_max = (1i128 << bit_width) - 1;
    if !(signed_min..=signed_max).contains(&value) && !(0..=unsigned_max).contains(&value) {
        return builder(format!(
            "metadata field \"{name}\" must be between {signed_min} and {signed_max} or between 0 and {unsigned_max}"
        ));
    }
    if bit_width == 8 || value <= signed_max {
        return value.try_into().map_err(|_| {
            PhantasmaError::Builder(format!("metadata field \"{name}\" must be an integer"))
        });
    }
    // Reference SDKs let callers provide unsigned values for signed VM integer
    // fields, so convert the upper half of the unsigned range into the signed
    // two's-complement representation used on the wire.
    (value - (1i128 << bit_width)).try_into().map_err(|_| {
        PhantasmaError::Builder(format!("metadata field \"{name}\" must be an integer"))
    })
}

fn validate_int256(name: &str, value: &BigInt) -> Result<()> {
    let signed_min = -(BigInt::from(1u8) << 255usize);
    let signed_max = (BigInt::from(1u8) << 255usize) - BigInt::from(1u8);
    let unsigned_max = (BigInt::from(1u8) << 256usize) - BigInt::from(1u8);
    if !(value >= &signed_min && value <= &signed_max
        || value >= &BigInt::zero() && value <= &unsigned_max)
    {
        return builder(format!(
            "metadata field \"{name}\" must be between {signed_min} and {signed_max} or between 0 and {unsigned_max}"
        ));
    }
    Ok(())
}

fn decode_metadata_hex(name: &str, value: &str) -> Result<Vec<u8>> {
    let text = value.trim();
    if text.is_empty() {
        return builder(format!(
            "metadata field \"{name}\" must be a byte array or hex string"
        ));
    }
    let text = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))
        .unwrap_or(text);
    let padded;
    let text = if text.len() % 2 == 0 {
        text
    } else {
        padded = format!("0{text}");
        padded.as_str()
    };
    hex::decode(text).map_err(|_| {
        PhantasmaError::Builder(format!(
            "metadata field \"{name}\" must be a byte array or hex string"
        ))
    })
}

fn write_dynamic_struct_with_schema(
    structure: &VMDynamicStruct,
    schema: &VMStructSchema,
) -> Result<Vec<u8>> {
    let mut writer = CarbonWriter::new();
    if !structure.write_with_schema(schema, &mut writer)? {
        return builder("metadata does not match schema");
    }
    Ok(writer.into_bytes())
}

fn default_dynamic_variable(vm_type: VMType) -> VMDynamicVariable {
    // Schema-bound struct serialization in the reference SDKs supplies default
    // values for absent fields. Public metadata builders perform stricter
    // validation before reaching this lower-level serializer.
    VMDynamicVariable::new(
        vm_type,
        match vm_type {
            VMType::Bytes => VMValue::Bytes(Vec::new()),
            VMType::Struct => VMValue::Struct(VMDynamicStruct::default()),
            VMType::Int8 | VMType::Int16 | VMType::Int32 | VMType::Int64 => VMValue::Int(0),
            VMType::Int256 => VMValue::Int256(BigInt::zero()),
            VMType::Bytes16 => VMValue::Bytes16(EMPTY_BYTES16),
            VMType::Bytes32 => VMValue::Bytes32(EMPTY_BYTES32),
            VMType::Bytes64 => VMValue::Bytes64(EMPTY_BYTES64),
            VMType::String => VMValue::String(String::new()),
            VMType::ArrayStruct => VMValue::ArrayStruct(VMStructArray::default()),
            VMType::ArrayDynamic => VMValue::ArrayDynamic(Vec::new()),
            VMType::ArrayBytes => VMValue::ArrayBytes(Vec::new()),
            VMType::ArrayInt8 => VMValue::ArrayInt8(Vec::new()),
            VMType::ArrayInt16 => VMValue::ArrayInt16(Vec::new()),
            VMType::ArrayInt32 => VMValue::ArrayInt32(Vec::new()),
            VMType::ArrayInt64 => VMValue::ArrayInt64(Vec::new()),
            VMType::ArrayInt256 => VMValue::ArrayInt256(Vec::new()),
            VMType::ArrayBytes16 => VMValue::ArrayBytes16(Vec::new()),
            VMType::ArrayBytes32 => VMValue::ArrayBytes32(Vec::new()),
            VMType::ArrayBytes64 => VMValue::ArrayBytes64(Vec::new()),
            VMType::ArrayString => VMValue::ArrayString(Vec::new()),
            VMType::Dynamic | VMType::Array => VMValue::None,
        },
    )
}

fn ensure_i128_range(value: i128, min: i128, max: i128, label: &str) -> Result<()> {
    if value < min || value > max {
        return serialization(format!("{label} value out of range: {value}"));
    }
    Ok(())
}

fn write_named_dynamic_variables(
    writer: &mut CarbonWriter,
    values: &[VMNamedDynamicVariable],
) -> Result<()> {
    writer.write4(ensure_u32_len(values.len())? as i32);
    for value in values {
        value.write_carbon(writer)?;
    }
    Ok(())
}

fn read_named_dynamic_variables(
    reader: &mut CarbonReader<'_>,
) -> Result<Vec<VMNamedDynamicVariable>> {
    let count = reader.read_length()?;
    (0..count)
        .map(|_| VMNamedDynamicVariable::read_carbon(reader))
        .collect()
}

fn write_dynamic_variables(writer: &mut CarbonWriter, values: &[VMDynamicVariable]) -> Result<()> {
    writer.write4(ensure_u32_len(values.len())? as i32);
    for value in values {
        value.write_carbon(writer)?;
    }
    Ok(())
}

fn read_dynamic_variables(reader: &mut CarbonReader<'_>) -> Result<Vec<VMDynamicVariable>> {
    let count = reader.read_length()?;
    (0..count)
        .map(|_| VMDynamicVariable::read_carbon(reader))
        .collect()
}

fn write_carbon_array<T: CarbonSerializable>(
    writer: &mut CarbonWriter,
    values: &[T],
) -> Result<()> {
    writer.write4(ensure_u32_len(values.len())? as i32);
    for value in values {
        value.write_carbon(writer)?;
    }
    Ok(())
}

fn read_carbon_array<T: CarbonSerializable>(reader: &mut CarbonReader<'_>) -> Result<Vec<T>> {
    let count = reader.read_length()?;
    (0..count).map(|_| T::read_carbon(reader)).collect()
}

fn validate_icon_data_uri(value: &str) -> Result<()> {
    let lower = value.to_ascii_lowercase();
    let valid_prefix = lower.starts_with("data:image/png;base64,")
        || lower.starts_with("data:image/jpeg;base64,")
        || lower.starts_with("data:image/webp;base64,");
    if !valid_prefix {
        return builder("token icon must be a png/jpeg/webp data URI");
    }
    let Some((_, payload)) = value.split_once(',') else {
        return builder("token icon data URI must include a non-empty base64 payload");
    };
    if payload.is_empty() {
        return builder("token icon data URI must include a non-empty base64 payload");
    }
    base64::engine::general_purpose::STANDARD
        .decode(payload)
        .map_err(|err| {
            PhantasmaError::Builder(format!(
                "token icon data URI contains invalid base64: {err}"
            ))
        })?;
    Ok(())
}
