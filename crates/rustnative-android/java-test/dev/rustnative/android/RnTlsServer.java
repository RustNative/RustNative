package dev.rustnative.android;

import android.net.http.HttpResponseCache;
import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProperties;
import java.io.IOException;
import java.io.InputStream;
import java.net.SocketTimeoutException;
import java.nio.charset.StandardCharsets;
import java.security.KeyPairGenerator;
import java.security.KeyStore;
import java.security.cert.X509Certificate;
import java.security.spec.ECGenParameterSpec;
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
    private static SSLSocketFactory usualFactory;
    private static HostnameVerifier usualVerifier;

    /** Starts the server, with a certificate made for it; its port. */
    static int start() throws Exception {
        KeyPairGenerator keys = KeyPairGenerator.getInstance(KeyProperties.KEY_ALGORITHM_EC, "AndroidKeyStore");
        keys.initialize(new KeyGenParameterSpec.Builder("rustnative-suite-tls", KeyProperties.PURPOSE_SIGN)
            .setAlgorithmParameterSpec(new ECGenParameterSpec("secp256r1"))
            .setDigests(KeyProperties.DIGEST_NONE, KeyProperties.DIGEST_SHA256,
                KeyProperties.DIGEST_SHA384, KeyProperties.DIGEST_SHA512)
            .build());
        keys.generateKeyPair();
        KeyStore store = KeyStore.getInstance("AndroidKeyStore");
        store.load(null);
        KeyManagerFactory managers = KeyManagerFactory.getInstance(KeyManagerFactory.getDefaultAlgorithm());
        managers.init(store, null);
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
