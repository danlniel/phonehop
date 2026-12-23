// The e2e test app's only code (built by build-test-apk.sh). Started with
//   am start -W -n org.phonehop.e2e/.Probe --es nonce <n> [--es mode write]
// it writes, with mode=write, one file into each of its four data places (CE, DE,
// Android/data, Android/obb) and two into its folder in Android/media: a text, and one that
// Android takes for a photo. Then it reports into files/probe.txt (written to a temp file
// and renamed, so a reader never sees half of it):
//   nonce=<n>
//   <place>=<the file's text or an error>|<"ok" when a new file can be made beside it>
//   android_id=<Settings.Secure.ANDROID_ID as this app sees it>
package org.phonehop.e2e;

import android.app.Activity;
import android.os.Bundle;
import android.provider.Settings;
import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.io.OutputStream;
import java.nio.charset.StandardCharsets;

public class Probe extends Activity {
    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        String nonce = getIntent().getStringExtra("nonce");
        boolean write = "write".equals(getIntent().getStringExtra("mode"));
        String[] names = {"ce", "de", "ext", "obb", "media", "photo"};
        String[] files = {"ce.txt", "de.txt", "ext.txt", "obb.txt", "media.txt", "photo.jpg"};
        File media = getExternalMediaDirs()[0];
        File[] dirs = {
            getFilesDir(),
            createDeviceProtectedStorageContext().getFilesDir(),
            getExternalFilesDir(null),
            getObbDir(),
            media,
            media,
        };
        StringBuilder out = new StringBuilder("nonce=" + nonce + "\n");
        for (int i = 0; i < names.length; i++) {
            String line;
            if (dirs[i] == null) {
                line = "error: no folder|error: no folder";
            } else {
                File f = new File(dirs[i], files[i]);
                String wrote = write ? put(f, names[i]) : "ok";
                line = !wrote.equals("ok")
                        ? wrote + "|-"
                        : get(f) + "|" + canCreate(new File(dirs[i], "probe-write.tmp"));
            }
            out.append(names[i]).append('=').append(line).append('\n');
        }
        out.append("android_id=")
                .append(Settings.Secure.getString(getContentResolver(), Settings.Secure.ANDROID_ID))
                .append('\n');
        File tmp = new File(getFilesDir(), "probe.txt.tmp");
        if (put(tmp, out.toString()).equals("ok")) {
            tmp.renameTo(new File(getFilesDir(), "probe.txt"));
        }
        finish();
    }

    private static String put(File f, String text) {
        try (OutputStream o = new FileOutputStream(f)) {
            o.write(text.getBytes(StandardCharsets.UTF_8));
            return "ok";
        } catch (Exception e) {
            return error(e);
        }
    }

    private static String get(File f) {
        try (InputStream in = new FileInputStream(f)) {
            byte[] buf = new byte[256];
            int n = in.read(buf);
            return n < 0 ? "" : new String(buf, 0, n, StandardCharsets.UTF_8);
        } catch (Exception e) {
            return error(e);
        }
    }

    private static String canCreate(File f) {
        String r = put(f, "w");
        f.delete();
        return r;
    }

    private static String error(Exception e) {
        return ("error: " + e).replace('\n', ' ').replace('|', '/');
    }
}
