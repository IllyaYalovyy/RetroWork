pub trait Convert<T> {
    fn keep(&self) -> T;
    fn convert(&self, value: T) -> T;

    fn optional(&self) {}
}
