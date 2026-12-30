package org.phonehop.helper;

import android.content.ContentResolver;
import android.content.ContentValues;
import android.net.Uri;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;

/** Rows that go to a provider together. */
final class Batch {
    private static final int MOST_ROWS = 500;
    /**
     * Android takes about 1 MB in one call, from everybody who asks the same provider. What is
     * more does not arrive, and `bulkInsert` answers as if there was nothing to write.
     */
    private static final long MOST_BYTES = 200_000;

    private final ContentResolver cr;
    private final Uri uri;
    private final Wire wire;
    private final List<ContentValues> rows = new ArrayList<>();
    private long bytes;

    Batch(ContentResolver cr, Uri uri, Wire wire) {
        this.cr = cr;
        this.uri = uri;
        this.wire = wire;
    }

    /** Writes the rows before it when there is no room for this one. */
    void add(ContentValues row) {
        long size = size(row);
        if (rows.size() == MOST_ROWS || bytes + size > MOST_BYTES) {
            write();
        }
        rows.add(row);
        bytes += size;
    }

    /** About what the row takes on its way: two bytes for each letter. */
    private static long size(ContentValues row) {
        long letters = 0;
        for (Map.Entry<String, Object> column : row.valueSet()) {
            letters += column.getKey().length() + String.valueOf(column.getValue()).length();
        }
        return 2 * letters;
    }

    /**
     * Writes and empties the batch. The provider writes row by row, and a bad row ends it: the
     * count says where it stopped, and the rest goes on behind it. A phone that ignores the
     * writes gets counted, too: it says "done" and has no new row.
     */
    void write() {
        while (!rows.isEmpty()) {
            long before = Rows.count(cr, uri);
            try {
                cr.bulkInsert(uri, rows.toArray(new ContentValues[0]));
                wire.wrote(Math.min(rows.size(), Math.max(0, Rows.count(cr, uri) - before)));
                rows.clear();
            } catch (RuntimeException e) {
                int done = (int) Math.min(rows.size() - 1, Math.max(0, Rows.count(cr, uri) - before));
                wire.wrote(done);
                wire.failed(e);
                rows.subList(0, done + 1).clear();
            }
        }
        bytes = 0;
    }
}
