package org.phonehop.helper;

import android.content.ContentResolver;
import android.content.ContentValues;
import android.database.Cursor;
import android.net.Uri;
import android.provider.CallLog;
import java.util.ArrayList;
import java.util.List;
import java.util.Set;
import org.json.JSONObject;

final class Calls {
    private static final int BATCH = 500;

    private Calls() {}

    static void export(Phone phone, Wire wire) throws Exception {
        ContentResolver cr = phone.getContentResolver();
        sims(cr, wire);
        long count = 0;
        // 4 is a voicemail: adb's shell may not read those.
        try (Cursor c = Rows.query(cr, CallLog.Calls.CONTENT_URI, null, "type!=4", "date")) {
            for (; c.moveToNext(); count++) {
                wire.line(new JSONObject().put("row", Rows.json(c)));
            }
        }
        wire.endExport(count);
    }

    /** The phone's SIMs. A phone that does not say loses nothing else. */
    static void sims(ContentResolver cr, Wire wire) throws Exception {
        try (Cursor c = Rows.query(cr, Uri.parse("content://telephony/siminfo"), null, null, "_id")) {
            while (c.moveToNext()) {
                wire.line(new JSONObject().put("sim", Rows.json(c)));
            }
        } catch (RuntimeException e) {
            System.err.println("SIMs: " + Main.reason(e));
        }
    }

    static void importAll(Phone phone, Wire wire) throws Exception {
        ContentResolver cr = phone.getContentResolver();
        Uri uri = CallLog.Calls.CONTENT_URI;
        Set<String> known = Rows.columns(cr, uri);
        List<ContentValues> batch = new ArrayList<>();
        for (JSONObject o = wire.read(); o != null; o = wire.read()) {
            batch.add(Rows.values(o.getJSONObject("row"), known));
            if (batch.size() == BATCH) {
                insert(cr, uri, batch, wire);
            }
        }
        insert(cr, uri, batch, wire);
        wire.endImport();
    }

    /**
     * Writes and empties the batch. The provider writes row by row, and a bad row ends it: the
     * count says where it stopped, and the rest goes on behind it. A phone that ignores the
     * writes gets counted, too: it says "done" and has no new row.
     */
    static void insert(ContentResolver cr, Uri uri, List<ContentValues> batch, Wire wire) {
        while (!batch.isEmpty()) {
            long before = Rows.count(cr, uri);
            try {
                cr.bulkInsert(uri, batch.toArray(new ContentValues[0]));
                wire.wrote(Math.min(batch.size(), Math.max(0, Rows.count(cr, uri) - before)));
                batch.clear();
            } catch (RuntimeException e) {
                int done = (int) Math.min(batch.size() - 1, Math.max(0, Rows.count(cr, uri) - before));
                wire.wrote(done);
                wire.failed(e);
                batch.subList(0, done + 1).clear();
            }
        }
    }
}
