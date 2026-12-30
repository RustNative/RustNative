package dev.rustnative.android;

import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProperties;
import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.io.InputStream;
import java.io.ObjectInputStream;
import java.io.ObjectOutputStream;
import java.io.OutputStream;
import java.nio.ByteBuffer;
import java.security.Key;
import java.security.KeyStore;
import java.security.KeyStoreSpi;
import java.security.Provider;
import java.security.Security;
import java.security.UnrecoverableKeyException;
import java.security.cert.Certificate;
import java.util.Collections;
import java.util.Date;
import java.util.Enumeration;
import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.SecretKey;
import javax.crypto.spec.GCMParameterSpec;

/**
 * An Android Keystore that finds no key, in place of the device's own, which
 * no test can stop: it answers what `AndroidKeyStoreSpi` does when its service
 * fails. Keys are still made by the device's.
 */
public final class RnLostKeystore extends KeyStoreSpi {
    private static final String NAME = "RnLostKeystore";
    // `android.system.keystore2.ResponseCode`.
    private static final int SYSTEM_ERROR = 4;
    private static final int PERMISSION_DENIED = 6;
    private static final int VALUE_CORRUPTED = 8;
    /** Of a key that is used for what it is not for (`KeymasterDefs`). */
    private static final int INCOMPATIBLE_PURPOSE = -3;

    private static final String SCRATCH = "rustnative.test.scratch";

    /** What looking up a key throws. */
    private static Exception failure;
    /** Or the key it answers. */
    private static SecretKey gone;
    /**
     * Or, as before Android 12, null for each look that fails: the first is
     * the lowest bit. The device's own Keystore answers the others.
     */
    private static int silent;
    private static int looks;

    /**
     * From here on the Keystore is the device's own (0), not there (1),
     * failing (2), refusing (3), or one whose key is damaged (4), invalidated
     * (5), or handed out and gone when it is used (6). Or an older Android's,
     * that finds nothing while it fails: at every look (7), at the first
     * alone (8), at all but the second (9), or at the first three (10).
     */
    static void stand(int in) throws Exception {
        Security.removeProvider(NAME);
        failure = null;
        looks = 0;
        silent = in == 7 ? ~0 : in == 8 ? 1 : in == 9 ? ~2 : in == 10 ? 7 : 0;
        if (in == 0) {
            return;
        }
        gone = null;
        if (in == 1) {
            failure = new IllegalStateException("Could not connect to Keystore service.");
        } else if (in == 5) {
            failure = new UnrecoverableKeyException("User changed or deleted their auth credentials");
        } else if (in == 6) {
            gone = scratch(KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT);
            own().deleteEntry(SCRATCH);
        } else if (in < 7) {
            failure = new UnrecoverableKeyException("Failed to obtain information about key");
            failure.initCause(refusal(
                in == 2 ? SYSTEM_ERROR : in == 3 ? PERMISSION_DENIED : VALUE_CORRUPTED));
        }
        Provider provider = new Provider(NAME, 1.0, "a Keystore that finds no key") {};
        provider.put("KeyStore.AndroidKeyStore", RnLostKeystore.class.getName());
        Security.insertProviderAt(provider, 1);
    }

    /** Removes the key secrets are sealed with, as another one's fault would. */
    static void forget() throws Exception {
        own().deleteEntry("rustnative.secure-storage");
    }

    private static KeyStore own() throws Exception {
        KeyStore store = KeyStore.getInstance("AndroidKeyStore");
        store.load(null);
        return store;
    }

    /** A key of the device's own for this test alone. */
    private static SecretKey scratch(int purposes) throws Exception {
        KeyGenerator generator = KeyGenerator.getInstance("AES", "AndroidKeyStore");
        generator.init(new KeyGenParameterSpec.Builder(SCRATCH, purposes)
            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE).build());
        return generator.generateKey();
    }

    /**
     * The device's own exception with the internal code {@code code}. Its
     * constructors are hidden, so one the device does throw is written out,
     * and read back with the other code.
     */
    private static Throwable refusal(int code) throws Exception {
        try {
            SecretKey key = scratch(KeyProperties.PURPOSE_ENCRYPT);
            try {
                Cipher.getInstance("AES/GCM/NoPadding")
                    .init(Cipher.DECRYPT_MODE, key, new GCMParameterSpec(128, new byte[12]));
            } catch (java.security.InvalidKeyException e) {
                return withCode(e.getCause(), code);
            }
            throw new AssertionError("a key that only encrypts was taken to decrypt");
        } finally {
            own().deleteEntry(SCRATCH);
        }
    }

    private static Throwable withCode(Throwable refusal, int code) throws Exception {
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        new ObjectOutputStream(out).writeObject(refusal);
        ByteBuffer bytes = ByteBuffer.wrap(out.toByteArray());
        int found = 0;
        for (int at = 0; at + 4 <= bytes.capacity(); at++) {
            if (bytes.getInt(at) == INCOMPATIBLE_PURPOSE) {
                bytes.putInt(at, code);
                found++;
            }
        }
        Throwable read = (Throwable) new ObjectInputStream(
            new ByteArrayInputStream(bytes.array())).readObject();
        if (found != 1 || !read.toString().contains("internal Keystore code: " + code + ")")) {
            throw new AssertionError(found + " codes changed: " + read);
        }
        return read;
    }

    @Override
    public Key engineGetKey(String alias, char[] password) throws UnrecoverableKeyException {
        if (gone != null) {
            return gone;
        }
        if (failure == null) {
            int look = Math.min(looks++, 31);
            try {
                return (silent >> look & 1) != 0 ? null : devices().getKey(alias, null);
            } catch (UnrecoverableKeyException e) {
                throw e;
            } catch (Exception e) {
                throw new AssertionError(e);
            }
        }
        if (failure instanceof UnrecoverableKeyException) {
            throw (UnrecoverableKeyException) failure;
        }
        throw (RuntimeException) failure;
    }

    /** As the device's own answers when it could not look. */
    @Override
    public boolean engineContainsAlias(String alias) {
        return false;
    }

    @Override
    public void engineLoad(InputStream stream, char[] password) {}

    @Override
    public Certificate[] engineGetCertificateChain(String alias) {
        return null;
    }

    @Override
    public Certificate engineGetCertificate(String alias) {
        return null;
    }

    @Override
    public Date engineGetCreationDate(String alias) {
        return null;
    }

    @Override
    public void engineSetKeyEntry(String alias, Key key, char[] password, Certificate[] chain) {}

    @Override
    public void engineSetKeyEntry(String alias, byte[] key, Certificate[] chain) {}

    @Override
    public void engineSetCertificateEntry(String alias, Certificate certificate) {}

    @Override
    public void engineDeleteEntry(String alias) throws java.security.KeyStoreException {
        try {
            devices().deleteEntry(alias);
        } catch (java.security.KeyStoreException e) {
            throw e;
        } catch (Exception e) {
            throw new AssertionError(e);
        }
    }

    /** The device's own, whatever stands before it. */
    private static KeyStore devices() throws Exception {
        KeyStore store = KeyStore.getInstance("AndroidKeyStore", "AndroidKeyStore");
        store.load(null);
        return store;
    }

    /** Whether the device's own has a key of the name {@code alias}. */
    static boolean has(String alias) throws Exception {
        return devices().containsAlias(alias);
    }

    @Override
    public Enumeration<String> engineAliases() {
        return Collections.emptyEnumeration();
    }

    @Override
    public int engineSize() {
        return 0;
    }

    @Override
    public boolean engineIsKeyEntry(String alias) {
        return false;
    }

    @Override
    public boolean engineIsCertificateEntry(String alias) {
        return false;
    }

    @Override
    public String engineGetCertificateAlias(Certificate certificate) {
        return null;
    }

    @Override
    public void engineStore(OutputStream stream, char[] password) {}
}
