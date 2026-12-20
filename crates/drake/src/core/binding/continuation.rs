use super::gesture::Interrupt;
use super::resolve::Candidate;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ChainId(u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RequestId(u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    Done,
    NoEffect,
}

#[derive(Debug)]
pub(crate) struct Pending {
    pub chain: ChainId,
    pub request: RequestId,
    pub generation: u64,
    pub rest: Vec<Candidate>,
}

#[derive(Debug, Default)]
pub struct Continuation {
    next_chain: u64,
    next_request: u64,
    pending: Option<Pending>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stale {
    NothingPending,
    OtherRequest,
    OldKeymap,
}

impl Continuation {
    pub(crate) fn begin(&mut self) -> ChainId {
        if let Some(p) = self.pending.take() {
            tracing::debug!(
                chain = p.chain.0,
                request = p.request.0,
                "bindings: pending request superseded"
            );
        }
        self.next_chain += 1;
        ChainId(self.next_chain)
    }

    pub(crate) fn park(
        &mut self,
        chain: ChainId,
        generation: u64,
        rest: Vec<Candidate>,
    ) -> RequestId {
        self.next_request += 1;
        let request = RequestId(self.next_request);
        self.pending = Some(Pending {
            chain,
            request,
            generation,
            rest,
        });
        request
    }

    pub(crate) fn take(&mut self, request: RequestId, generation: u64) -> Result<Pending, Stale> {
        let p = self.pending.as_ref().ok_or(Stale::NothingPending)?;
        if p.request != request {
            return Err(Stale::OtherRequest);
        }
        let p = self.pending.take().ok_or(Stale::NothingPending)?;
        if p.generation != generation {
            return Err(Stale::OldKeymap);
        }
        Ok(p)
    }

    pub fn invalidate(&mut self, reason: Interrupt) -> Option<RequestId> {
        let p = self.pending.take()?;
        tracing::debug!(
            ?reason,
            chain = p.chain.0,
            request = p.request.0,
            "bindings: pending request invalidated"
        );
        Some(p.request)
    }

    pub fn pending(&self) -> Option<(ChainId, RequestId)> {
        self.pending.as_ref().map(|p| (p.chain, p.request))
    }
}
