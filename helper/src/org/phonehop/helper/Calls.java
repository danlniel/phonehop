package org.phonehop.helper;

import android.content.ContentResolver;
import android.database.Cursor;
import android.net.Uri;
import android.provider.CallLog;
import java.util.Set;
import org.json.JSONObject;

final class Calls {
    private Calls() {}

    static void export(Phone phone, Wire wire) throws Exception {
        ContentResolver cr = phone.getContentResolver();
        Sims.export(wire);
        long count = 0;
        // 4 is a voicemail: adb's shell may not read those.
        try (Cursor c = Rows.query(cr, CallLog.Calls.CONTENT_URI, null, "type!=4", "date")) {
            for (; c.moveToNext(); count++) {
                wire.line(new JSONObject().put("row", Rows.json(c)));
            }
        }
        wire.endExport(count);
    }

    static void importAll(Phone phone, Wire wire) throws Exception {
        ContentResolver cr = phone.getContentResolver();
        Uri uri = CallLog.Calls.CONTENT_URI;
        Set<String> known = Rows.columns(cr, uri);
        Batch batch = new Batch(cr, uri, wire);
        for (JSONObject o = wire.read(); o != null; o = wire.read()) {
            batch.add(Rows.values(o.getJSONObject("row"), known));
        }
        batch.write();
        wire.endImport();
    }
}
