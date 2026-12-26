package org.phonehop.helper;

import android.content.ContentResolver;
import android.content.ContentValues;
import android.database.Cursor;
import android.net.Uri;
import java.util.Arrays;
import java.util.HashSet;
import java.util.Iterator;
import java.util.Set;
import org.json.JSONException;
import org.json.JSONObject;

/** A row of a provider as JSON, and back. */
final class Rows {
    private Rows() {}

    /** Every column that has a value. Bytes are left out: they go beside the line. */
    static JSONObject json(Cursor c) throws JSONException {
        JSONObject o = new JSONObject();
        for (int i = 0; i < c.getColumnCount(); i++) {
            switch (c.getType(i)) {
                case Cursor.FIELD_TYPE_INTEGER:
                    o.put(c.getColumnName(i), c.getLong(i));
                    break;
                case Cursor.FIELD_TYPE_FLOAT:
                    o.put(c.getColumnName(i), c.getDouble(i));
                    break;
                case Cursor.FIELD_TYPE_STRING:
                    o.put(c.getColumnName(i), c.getString(i));
                    break;
                default:
                    break;
            }
        }
        return o;
    }

    /** `known`: the columns this phone has; others are left out. null: all of them. */
    static ContentValues values(JSONObject o, Set<String> known) throws JSONException {
        ContentValues v = new ContentValues();
        for (Iterator<String> it = o.keys(); it.hasNext(); ) {
            String key = it.next();
            if (known != null && !known.contains(key)) {
                continue;
            }
            Object value = o.get(key);
            if (value == JSONObject.NULL) {
                v.putNull(key);
            } else if (value instanceof Number && !(value instanceof Double)) {
                v.put(key, ((Number) value).longValue());
            } else if (value instanceof Double) {
                v.put(key, (Double) value);
            } else {
                v.put(key, value.toString());
            }
        }
        return v;
    }

    static Set<String> columns(ContentResolver cr, Uri uri) {
        try (Cursor c = query(cr, uri, null, "0=1", null)) {
            return new HashSet<>(Arrays.asList(c.getColumnNames()));
        }
    }

    static long count(ContentResolver cr, Uri uri) {
        try (Cursor c = query(cr, uri, new String[] {"_id"}, null, null)) {
            return c.getCount();
        }
    }

    /** Android answers null when a provider is not there; a loop would take it for "empty". */
    static Cursor query(ContentResolver cr, Uri uri, String[] columns, String where, String sort) {
        Cursor c = cr.query(uri, columns, where, null, sort);
        if (c == null) {
            throw new IllegalStateException("no answer from " + uri.getAuthority());
        }
        return c;
    }
}
