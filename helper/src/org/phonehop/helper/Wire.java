package org.phonehop.helper;

import java.io.BufferedInputStream;
import java.io.BufferedOutputStream;
import java.io.ByteArrayOutputStream;
import java.io.EOFException;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.nio.charset.StandardCharsets;
import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

/** One JSON object per line; a line with "bytes": N is followed by N raw bytes. */
final class Wire {
    private static final int REASONS = 5;
    private final InputStream in;
    private final OutputStream out;
    private long written;
    private long failed;
    private long withoutPhoto;
    private final JSONArray why = new JSONArray();

    Wire(InputStream in, OutputStream out) {
        this.in = new BufferedInputStream(in, 1 << 18);
        this.out = new BufferedOutputStream(out, 1 << 18);
    }

    void line(JSONObject o) throws IOException {
        out.write(o.toString().getBytes(StandardCharsets.UTF_8));
        out.write('\n');
    }

    void bytes(byte[] b) throws IOException {
        out.write(b);
    }

    /** The next line; null at the end of the input, also when the last line was cut. */
    JSONObject read() throws IOException, JSONException {
        ByteArrayOutputStream line = new ByteArrayOutputStream();
        for (int b = in.read(); b != '\n'; b = in.read()) {
            if (b < 0) {
                return null;
            }
            line.write(b);
        }
        return new JSONObject(new String(line.toByteArray(), StandardCharsets.UTF_8));
    }

    byte[] readBytes(int n) throws IOException {
        byte[] b = new byte[n];
        for (int at = 0; at < n; ) {
            int got = in.read(b, at, n - at);
            if (got < 0) {
                throw new EOFException("the input ended inside a file");
            }
            at += got;
        }
        return b;
    }

    void wrote(long n) {
        written += n;
    }

    /** A contact that was written, but Android could not take its photo. */
    void withoutPhoto() {
        withoutPhoto++;
    }

    void failed(Throwable e) {
        failed++;
        if (why.length() < REASONS) {
            why.put(Main.reason(e));
        }
    }

    void endExport(long count) throws IOException, JSONException {
        line(new JSONObject().put("end", new JSONObject().put("count", count)));
        out.flush();
    }

    void endImport() throws IOException, JSONException {
        JSONObject end = new JSONObject();
        end.put("written", written).put("failed", failed).put("why", why);
        end.put("without_photo", withoutPhoto);
        line(new JSONObject().put("end", end));
        out.flush();
    }
}
