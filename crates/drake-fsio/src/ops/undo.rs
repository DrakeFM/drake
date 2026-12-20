pub trait Edit {
    type Target;
    type Output;

    fn edit(&mut self, target: &mut Self::Target) -> Self::Output;
    fn undo(&mut self, target: &mut Self::Target) -> Self::Output;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Breakage {
    None,
    Transient,
    Permanent,
}

pub trait MaybeErr {
    fn breakage(&self) -> Breakage;
}

impl<T> MaybeErr for std::io::Result<T> {
    fn breakage(&self) -> Breakage {
        match self {
            Ok(_) => Breakage::None,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Breakage::Permanent,
            Err(_) => Breakage::Transient,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Undo,
    Redo,
}
