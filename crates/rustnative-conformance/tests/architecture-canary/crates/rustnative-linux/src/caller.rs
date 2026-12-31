pub async fn known(http: &dyn HttpService) { http.execute(HttpRequest::get("https://a")).await }
pub fn new_and_unknown() { std::net::TcpStream::connect("10.0.0.7:80"); }
pub async fn by_the_library() { tokio_tungstenite::connect_async("ws://10.0.0.7").await }
pub fn by_hand() { tokio::net::TcpSocket::new_v4(); }
#[cfg(test)]
fn a_tests_own() { rustnative_core::HttpRequest::get("http://a"); }
