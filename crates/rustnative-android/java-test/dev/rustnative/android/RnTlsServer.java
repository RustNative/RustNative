package dev.rustnative.android;

import android.net.http.HttpResponseCache;
import java.io.ByteArrayInputStream;
import java.io.IOException;
import java.io.InputStream;
import java.net.SocketTimeoutException;
import java.nio.charset.StandardCharsets;
import java.security.KeyPair;
import java.security.KeyPairGenerator;
import java.security.KeyStore;
import java.security.Signature;
import java.security.cert.Certificate;
import java.security.cert.CertificateFactory;
import java.security.cert.X509Certificate;
import java.security.spec.ECGenParameterSpec;
import java.util.HashMap;
import java.util.Map;
import javax.net.ssl.HostnameVerifier;
import javax.net.ssl.HttpsURLConnection;
import javax.net.ssl.KeyManagerFactory;
import javax.net.ssl.SSLContext;
import javax.net.ssl.SSLServerSocket;
import javax.net.ssl.SSLSession;
import javax.net.ssl.SSLSocket;
import javax.net.ssl.SSLSocketFactory;
import javax.net.ssl.TrustManager;
import javax.net.ssl.X509TrustManager;

/**
 * An HTTPS server on this device that says what it was sent, for the
 * suite's tests of certificate pins: only the pins stand between it and the
 * client, which trusts it otherwise ({@link #trusted}).
 */
final class RnTlsServer {
    private RnTlsServer() {}

    private static final StringBuilder RECEIVED = new StringBuilder();
    /** How many connections carried a request, since the last call. */
    private static int connections;
    /** The servers' keys, by the numbers the tests give them; made when first asked for. */
    private static final Map<Integer, KeyPair> KEYS = new HashMap<>();
    private static SSLSocketFactory usualFactory;
    private static HostnameVerifier usualVerifier;

    private static synchronized KeyPair key(int number) throws Exception {
        KeyPair key = KEYS.get(number);
        if (key == null) {
            KeyPairGenerator keys = KeyPairGenerator.getInstance("EC");
            keys.initialize(new ECGenParameterSpec("secp256r1"));
            key = keys.generateKeyPair();
            KEYS.put(number, key);
        }
        return key;
    }

    /** The subject public key info of key {@code number}. */
    static byte[] publicKey(int number) throws Exception {
        return key(number).getPublic().getEncoded();
    }

    /** Key {@code number}'s signature of {@code bytes}: ECDSA with SHA-256. */
    static byte[] sign(int number, byte[] bytes) throws Exception {
        Signature signature = Signature.getInstance("SHA256withECDSA");
        signature.initSign(key(number).getPrivate());
        signature.update(bytes);
        return signature.sign();
    }

    /** Starts a server that shows {@code certificate}, which is for key {@code number}; its port. */
    static int start(int number, byte[] certificate) throws Exception {
        Certificate shown = CertificateFactory.getInstance("X.509")
            .generateCertificate(new ByteArrayInputStream(certificate));
        KeyStore store = KeyStore.getInstance(KeyStore.getDefaultType());
        store.load(null);
        store.setKeyEntry("suite", key(number).getPrivate(), new char[0], new Certificate[] {shown});
        KeyManagerFactory managers = KeyManagerFactory.getInstance(KeyManagerFactory.getDefaultAlgorithm());
        managers.init(store, new char[0]);
        SSLContext context = SSLContext.getInstance("TLS");
        context.init(managers.getKeyManagers(), null, null);
        final SSLServerSocket server =
            (SSLServerSocket) context.getServerSocketFactory().createServerSocket(0);
        Thread thread = new Thread(() -> {
            while (true) {
                final SSLSocket client;
                try {
                    client = (SSLSocket) server.accept();
                } catch (IOException gone) {
                    return;
                }
                // One each: a client keeps its connections for the next request.
                Thread connection = new Thread(() -> serve(client), "rustnative-suite-tls-client");
                connection.setDaemon(true);
                connection.start();
            }
        }, "rustnative-suite-tls");
        thread.setDaemon(true);
        thread.start();
        return server.getLocalPort();
    }

    /**
     * Takes each request in, whole once nothing more comes, and redirects it
     * to where nothing answers. The answer may be cached.
     */
    private static void serve(SSLSocket client) {
        boolean counted = false;
        boolean asked = false;
        byte[] buffer = new byte[4096];
        try (SSLSocket open = client) {
            open.setSoTimeout(300);
            InputStream in = open.getInputStream();
            while (true) {
                int read;
                try {
                    read = in.read(buffer);
                } catch (SocketTimeoutException whole) {
                    if (asked) {
                        asked = false;
                        open.getOutputStream().write(("HTTP/1.1 302 Found\r\n"
                            + "Location: https://127.0.0.1:1/\r\nCache-Control: max-age=600\r\n"
                            + "Content-Length: 0\r\n\r\n").getBytes(StandardCharsets.UTF_8));
                    }
                    continue;
                }
                if (read < 0) {
                    return;
                }
                asked = true;
                synchronized (RECEIVED) {
                    RECEIVED.append(new String(buffer, 0, read, StandardCharsets.UTF_8));
                    connections += counted ? 0 : 1;
                }
                counted = true;
            }
        } catch (IOException refused) {
            // The client let go: in the handshake, when nothing was sent.
        }
    }

    /** How many connections carried their first request since the last call. */
    static int connections() {
        synchronized (RECEIVED) {
            int made = connections;
            connections = 0;
            return made;
        }
    }

    /** Gives the application a cache of HTTP answers, or takes it away. */
    static void cache(android.content.Context context, boolean on) throws IOException {
        if (on) {
            HttpResponseCache.install(new java.io.File(context.getCacheDir(), "suite-http"), 1 << 20);
        } else {
            HttpResponseCache installed = HttpResponseCache.getInstalled();
            if (installed != null) {
                installed.delete();
            }
        }
    }

    /** Everything sent to the server since the last call. */
    static String received() {
        synchronized (RECEIVED) {
            String received = RECEIVED.toString();
            RECEIVED.setLength(0);
            return received;
        }
    }

    /**
     * While {@code on}, this process accepts any certificate for any host,
     * as when a trusted authority issued it: what is left to refuse one is
     * its pins.
     */
    static void trusted(boolean on) throws Exception {
        if (!on) {
            HttpsURLConnection.setDefaultSSLSocketFactory(usualFactory);
            HttpsURLConnection.setDefaultHostnameVerifier(usualVerifier);
            return;
        }
        usualFactory = HttpsURLConnection.getDefaultSSLSocketFactory();
        usualVerifier = HttpsURLConnection.getDefaultHostnameVerifier();
        SSLContext context = SSLContext.getInstance("TLS");
        context.init(null, new TrustManager[] {new X509TrustManager() {
            @Override public void checkClientTrusted(X509Certificate[] chain, String type) {}
            @Override public void checkServerTrusted(X509Certificate[] chain, String type) {}
            @Override public X509Certificate[] getAcceptedIssuers() { return new X509Certificate[0]; }
        }}, null);
        HttpsURLConnection.setDefaultSSLSocketFactory(context.getSocketFactory());
        HttpsURLConnection.setDefaultHostnameVerifier((String host, SSLSession session) -> true);
    }
}
