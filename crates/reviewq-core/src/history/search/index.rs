use reviewq_store::{IndexReader, IndexWriter};

use crate::Core;
use crate::Error;

/// Disposable candidate coverage for one observed and authorized native source.
pub trait SearchIndex: Send + Sync {
    fn reader(&self, key: [u8; 32], trigram: &str) -> Option<Box<dyn CandidateIndex>>;
    fn proof(&self, source: [u8; 32]) -> Option<IndexProof>;
    fn writer(
        &self,
        key: [u8; 32],
        reuse: Option<IndexProof>,
    ) -> Result<Box<dyn CandidateWriter>, Error>;
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub struct IndexProof {
    pub source: [u8; 32],
    pub observation: [u8; 32],
    pub high_water: u64,
    pub covered_through: u64,
    pub prefix_hash: [u8; 32],
    pub capped: bool,
}

pub trait CandidateIndex {
    fn covered_through(&self) -> u64;

    /// Return an inclusive search position. Uncertified records remain candidates.
    fn next(&self, record: u64, reverse: bool) -> Result<Option<u64>, Error>;
}

pub trait CandidateWriter {
    fn covered_through(&self) -> u64;
    fn begin_record(&mut self, start: u64) -> Result<(), Error>;
    fn folded_chunk(&mut self, folded: &str) -> Result<(), Error>;
    fn commit_record(&mut self, end: u64, certified: bool) -> Result<(), Error>;

    /// Publish only complete coverage. Discard the current uncommitted record.
    fn publish(self: Box<Self>, proof: IndexProof) -> Result<(), Error>;
}

impl SearchIndex for Core {
    fn reader(&self, key: [u8; 32], trigram: &str) -> Option<Box<dyn CandidateIndex>> {
        let reader = self.store().search_index().reader(key, trigram)?;
        Some(Box::new(reader))
    }

    fn proof(&self, source: [u8; 32]) -> Option<IndexProof> {
        self.store()
            .search_index()
            .proof(source)
            .map(IndexProof::from)
    }

    fn writer(
        &self,
        key: [u8; 32],
        reuse: Option<IndexProof>,
    ) -> Result<Box<dyn CandidateWriter>, Error> {
        let writer = self
            .store()
            .search_index()
            .writer(key, reuse.map(reviewq_store::IndexProof::from))?;
        Ok(Box::new(writer))
    }
}

impl CandidateIndex for IndexReader {
    fn covered_through(&self) -> u64 {
        IndexReader::covered_through(self)
    }

    fn next(&self, record: u64, reverse: bool) -> Result<Option<u64>, Error> {
        IndexReader::next(self, record, reverse).map_err(Error::from)
    }
}

impl CandidateWriter for IndexWriter {
    fn covered_through(&self) -> u64 {
        IndexWriter::covered_through(self)
    }

    fn begin_record(&mut self, start: u64) -> Result<(), Error> {
        IndexWriter::begin_record(self, start).map_err(Error::from)
    }

    fn folded_chunk(&mut self, folded: &str) -> Result<(), Error> {
        IndexWriter::folded_chunk(self, folded).map_err(Error::from)
    }

    fn commit_record(&mut self, end: u64, certified: bool) -> Result<(), Error> {
        IndexWriter::commit_record(self, end, certified).map_err(Error::from)
    }

    fn publish(self: Box<Self>, proof: IndexProof) -> Result<(), Error> {
        IndexWriter::publish(*self, proof.into()).map_err(Error::from)
    }
}

impl From<reviewq_store::IndexProof> for IndexProof {
    fn from(proof: reviewq_store::IndexProof) -> Self {
        Self {
            source: proof.source,
            observation: proof.observation,
            high_water: proof.high_water,
            covered_through: proof.covered_through,
            prefix_hash: proof.prefix_hash,
            capped: proof.capped,
        }
    }
}

impl From<IndexProof> for reviewq_store::IndexProof {
    fn from(proof: IndexProof) -> Self {
        Self {
            source: proof.source,
            observation: proof.observation,
            high_water: proof.high_water,
            covered_through: proof.covered_through,
            prefix_hash: proof.prefix_hash,
            capped: proof.capped,
        }
    }
}
