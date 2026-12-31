package dev.rustnative.android;

import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.HttpURLConnection;
import java.net.MalformedURLException;
import java.net.URL;
import java.security.GeneralSecurityException;
import java.security.MessageDigest;
import java.security.cert.Certificate;
import java.util.ArrayList;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import javax.net.ssl.HostnameVerifier;
import javax.net.ssl.HttpsURLConnection;
import javax.net.ssl.SSLException;
import javax.net.ssl.SSLSession;

/**
 * HTTP over {@code HttpsURLConnection} with the system trust store
 * ({@code services/http.rs}): one request, one answer. Redirects are the
 * caller's: each hop is a call here, so each is held to the pins.
 *
 * <p>Every connection is made by {@link #connect}, which gives each https
 * one of a client with pins a {@link Pins} verifier. Android asks the
 * verifier between the handshake and the first byte of the request, so a
 * server with another certificate never sees a header or a body (L6-F33).
 * Connections are pooled by verifier, and two {@link Pins} are equal only
 * for the same client, whose pins never change: a request reuses a
 * connection its own pins let through and no other. A client without pins
 * is left to the platform, with its pool and the application's
 * {@code HttpResponseCache}.
 *
 * <p>Which host has pins is not decided here: this class cannot tell which
 * host a URL leads to, since the connection reads the URL itself. The
 * verifier is handed the host that was connected to, and Rust says what the
 * pins of the request being sent make of it ({@link RnBridge#nativePin}).
 */
final class RnHttp {
    private RnHttp() {}

    /** A response, read field by field from Rust. */
    static final class Response {
        int status;
        String[] headers = new String[0];
        byte[] body = new byte[0];
        String error;
        /** Whether the host connected to has pins. */
        volatile boolean pinned;
        /** Why the certificate was refused, or null. */
        volatile String refused;
        volatile HttpURLConnection connection;
        volatile boolean timedOut;
    }

    /** The host's own name check, and then the certificate's key. */
    private static final class Pins implements HostnameVerifier {
        /** The client whose pins these are: a number Rust gives out once. */
        private final long client;
        /** The application's name check, which an approval rests on too. */
        private final HostnameVerifier names = HttpsURLConnection.getDefaultHostnameVerifier();
        private final Response response;

        Pins(long client, Response response) {
            this.client = client;
            this.response = response;
        }

        @Override
        public boolean verify(String host, SSLSession session) {
            if (!names.verify(host, session)) {
                response.refused = "the certificate is not " + host + "'s";
                return false;
            }
            try {
                return allows(host, session.getPeerCertificates()[0]);
            } catch (SSLException e) {
                response.refused = host + "'s certificate could not be checked: " + e;
                return false;
            }
        }

        /** Whether the pins of the request being sent allow {@code host} this certificate. */
        boolean allows(String host, Certificate leaf) {
            try {
                // Its subject public key info, which outlives the certificate (CRY-5).
                byte[] key = leaf.getPublicKey().getEncoded();
                if (key == null) {
                    throw new GeneralSecurityException("its key has no encoding");
                }
                byte[] digest = MessageDigest.getInstance("SHA-256").digest(key);
                int answer = RnBridge.nativePin(host, digest);
                boolean allowed = answer == Rn.PIN_NONE || answer == Rn.PIN_ALLOWED;
                response.pinned = answer != Rn.PIN_NONE;
                response.refused = allowed ? null : host + "'s certificate matches none of its "
                    + "pins: the SHA-256 of its key is " + hex(digest);
                return allowed;
            } catch (GeneralSecurityException e) {
                response.refused = host + "'s certificate could not be checked: " + e;
                return false;
            }
        }

        /** The pool's question: may a connection one let through serve the other? */
        @Override
        public boolean equals(Object other) {
            return other instanceof Pins && client == ((Pins) other).client
                && names == ((Pins) other).names;
        }

        @Override
        public int hashCode() {
            return Long.hashCode(client);
        }
    }

    static String hex(byte[] bytes) {
        StringBuilder out = new StringBuilder(bytes.length * 2);
        for (byte b : bytes) {
            out.append(String.format(Locale.ROOT, "%02x", b));
        }
        return out.toString();
    }

    /**
     * Connects to {@code url}, its certificate checked, ready for
     * {@code body}. The only place a connection is made.
     */
    private static void connect(Response response, long client, String method, URL url,
        String[] headers, byte[] body, int timeoutMillis) throws IOException {
        HttpURLConnection connection = (HttpURLConnection) url.openConnection();
        response.connection = connection;
        connection.setRequestMethod(method);
        connection.setConnectTimeout(timeoutMillis);
        connection.setReadTimeout(timeoutMillis);
        connection.setInstanceFollowRedirects(false);
        for (int i = 0; i + 1 < headers.length; i += 2) {
            connection.addRequestProperty(headers[i], headers[i + 1]);
        }
        if (connection.getRequestProperty("User-Agent") == null) {
            connection.setRequestProperty("User-Agent", "RustNative");
        }
        // Before the connection is made: afterwards it is refused, which is
        // how a pinned request came to carry no body (L6-F33).
        if (carriesBody(method, body)) {
            connection.setDoOutput(true);
            // Without a length the platform keeps the body, and sends the
            // request again by itself when a connection ends before the
            // answer: a server that had taken an order takes it twice.
            connection.setFixedLengthStreamingMode(body.length);
        }
        // By the client and never by the URL: which host this leads to is
        // known once it is connected.
        Pins check = null;
        if (client != 0) {
            // A cached answer comes without a certificate.
            connection.setUseCaches(false);
            if (connection instanceof HttpsURLConnection) {
                check = new Pins(client, response);
                ((HttpsURLConnection) connection).setHostnameVerifier(check);
            }
        }
        connection.connect();
        // The verifier is not asked about a connection that is reused, so
        // what it shows is asked about here.
        if (check != null && !check.allows(url.getHost(),
                ((HttpsURLConnection) connection).getServerCertificates()[0])) {
            throw new IOException(response.refused);
        }
    }

    private static boolean carriesBody(String method, byte[] body) {
        return body.length > 0 || method.equals("POST") || method.equals("PUT")
            || method.equals("PATCH");
    }

    /**
     * Sends one request and reads its answer; {@link Response#error} says
     * why there is none. {@code client} is 0 for a client without pins, and
     * otherwise a number no other client has. {@code headers} alternate name
     * and value. The calling thread is the one the verifier runs on. A
     * watchdog disconnects after {@code timeoutMillis}, so the time limit is
     * total (L3-F36).
     */
    static Response exchange(long client, String method, String url, String[] headers,
        byte[] body, int timeoutMillis, int limit) {
        final Response response = new Response();
        final long deadline = System.nanoTime() + timeoutMillis * 1_000_000L;
        Thread watchdog = new Thread(() -> {
            try {
                Thread.sleep(timeoutMillis);
            } catch (InterruptedException done) {
                return;
            }
            response.timedOut = true;
            HttpURLConnection connection = response.connection;
            if (connection != null) {
                connection.disconnect();
            }
        }, "rustnative-http-deadline");
        watchdog.setDaemon(true);
        watchdog.start();
        try {
            if (body.length > 0 && (method.equals("GET") || method.equals("HEAD"))) {
                // The platform would send it as a POST.
                throw new IOException("a " + method + " carries no body on Android");
            }
            connect(response, client, method, new URL(url), headers, body, timeoutMillis);
            HttpURLConnection connection = response.connection;
            if (carriesBody(method, body)) {
                try (OutputStream out = connection.getOutputStream()) {
                    out.write(body);
                }
            }
            response.status = connection.getResponseCode();
            response.headers = headersOf(connection);
            InputStream in = response.status >= 400
                ? connection.getErrorStream() : connection.getInputStream();
            if (in != null) {
                response.body = drain(in, limit, deadline);
            }
        } catch (Exception e) {
            response.error = response.timedOut
                ? "the request timed out" : failure(url, response.refused, e);
        } finally {
            watchdog.interrupt();
            if (response.connection != null) {
                response.connection.disconnect();
            }
        }
        return response;
    }

    /**
     * What is told of a request that failed. It names the host and no more of
     * the address: a path, a query, a fragment or a login may be a secret, and
     * an error ends up in a log. The platform quotes the whole address where
     * it cannot read it ("Invalid host: http://..."), so of an exception with
     * an address in it, or about what it was given, only the kind is told.
     */
    private static String failure(String url, String refused, Exception e) {
        String host;
        try {
            host = new URL(url).getHost();
        } catch (MalformedURLException unreadable) {
            return "the request's address is not a URL";
        }
        String reason = refused;
        if (reason == null) {
            String words = e.getMessage();
            boolean told = (e instanceof IOException || e instanceof SecurityException)
                && words != null && !words.matches("(?is).*(//|https?:).*");
            reason = told ? words : e.getClass().getSimpleName();
        }
        // Not where the path may be part of what was read as the host.
        boolean plain = host != null && host.matches("[\\w.:\\[\\]-]+");
        return "the request" + (plain ? " to " + host : "") + " failed: " + reason;
    }

    private static String[] headersOf(HttpURLConnection connection) {
        List<String> pairs = new ArrayList<>();
        for (Map.Entry<String, List<String>> entry : connection.getHeaderFields().entrySet()) {
            if (entry.getKey() == null) {
                continue;
            }
            for (String value : entry.getValue()) {
                pairs.add(entry.getKey());
                pairs.add(value);
            }
        }
        return pairs.toArray(new String[0]);
    }

    /** What {@code in} holds, failing past {@code limit} bytes or the deadline (L3-F36). */
    private static byte[] drain(InputStream in, int limit, long deadline) throws IOException {
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        byte[] buffer = new byte[8192];
        for (int read; (read = in.read(buffer)) > 0; ) {
            if (read > limit - out.size()) {
                throw new IOException("the response is larger than the request's limit of " + limit + " bytes");
            }
            if (System.nanoTime() > deadline) {
                throw new IOException("the request timed out");
            }
            out.write(buffer, 0, read);
        }
        return out.toByteArray();
    }

    static int status(Response response) { return response.status; }
    static String[] headers(Response response) { return response.headers; }
    static byte[] body(Response response) { return response.body; }
    static boolean pinned(Response response) { return response.pinned; }
    static String error(Response response) { return response.error; }
}
