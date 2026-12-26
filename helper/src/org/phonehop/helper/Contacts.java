package org.phonehop.helper;

import android.accounts.Account;
import android.content.ContentProviderOperation;
import android.content.ContentResolver;
import android.content.ContentUris;
import android.content.ContentValues;
import android.content.SyncAdapterType;
import android.content.res.AssetFileDescriptor;
import android.database.Cursor;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.net.Uri;
import android.os.Build;
import android.os.TransactionTooLargeException;
import android.provider.ContactsContract;
import android.provider.ContactsContract.CommonDataKinds.GroupMembership;
import android.provider.ContactsContract.CommonDataKinds.Photo;
import android.provider.ContactsContract.Data;
import android.provider.ContactsContract.Groups;
import android.provider.ContactsContract.RawContacts;
import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.Map;
import org.json.JSONArray;
import org.json.JSONObject;

final class Contacts {
    private static final String[] DATA = {
        "mimetype", "data1", "data2", "data3", "data4", "data5", "data6", "data7", "data8",
        "data9", "data10", "is_super_primary"
    };

    /** Android takes at most 1 MB in one call. The rest of it is for the contact's other rows. */
    private static final int LARGEST_PHOTO = 700 * 1024;
    /** From Android 11 on, a maker's Android says what the phone's own account is called. */
    private static final boolean NAMES_ITS_ACCOUNT = Build.VERSION.SDK_INT >= 30;

    private Contacts() {}

    static void export(Phone phone, Wire wire, boolean files) throws Exception {
        ContentResolver cr = phone.getContentResolver();
        wire.line(new JSONObject().put("about", about(phone)));
        Map<Long, String> groups = new HashMap<>();
        try (Cursor c = Rows.query(cr, Groups.CONTENT_URI, new String[] {"_id", "title"},
                "deleted=0", null)) {
            while (c.moveToNext()) {
                groups.put(c.getLong(0), c.getString(1));
            }
        }
        long count = 0;
        try (Cursor c = Rows.query(cr, RawContacts.CONTENT_URI,
                new String[] {"_id", "account_type", "starred"}, "deleted=0", "_id")) {
            while (c.moveToNext()) {
                long id = c.getLong(0);
                JSONObject o = new JSONObject();
                o.put("account_type", c.isNull(1) ? JSONObject.NULL : c.getString(1));
                o.put("starred", c.getInt(2));
                JSONArray data = new JSONArray();
                JSONArray in = new JSONArray();
                boolean hasPhoto = false;
                try (Cursor d = Rows.query(cr, Data.CONTENT_URI, DATA, "raw_contact_id=" + id,
                        "_id")) {
                    while (d.moveToNext()) {
                        String kind = d.getString(0);
                        if (Photo.CONTENT_ITEM_TYPE.equals(kind)) {
                            hasPhoto = true;
                        } else if (GroupMembership.CONTENT_ITEM_TYPE.equals(kind)) {
                            String title = groups.get(d.getLong(1));
                            if (title != null) {
                                in.put(title);
                            }
                        } else {
                            data.put(Rows.json(d));
                        }
                    }
                }
                o.put("data", data).put("groups", in);
                byte[] photo = files && hasPhoto ? photo(cr, id) : null;
                if (photo != null) {
                    o.put("bytes", photo.length);
                }
                wire.line(o);
                if (photo != null) {
                    wire.bytes(photo);
                }
                count++;
            }
        }
        wire.endExport(count);
    }

    /**
     * The phone's own account; the accounts whose contacts something on the phone syncs; and those
     * of them that only copy the phone's contacts for an app.
     */
    private static JSONObject about(Phone phone) throws Exception {
        JSONArray synced = new JSONArray();
        JSONArray copies = new JSONArray();
        for (SyncAdapterType t : ContentResolver.getSyncAdapterTypes()) {
            if (ContactsContract.AUTHORITY.equals(t.authority)) {
                synced.put(t.accountType);
                if (!t.supportsUploading()) {
                    copies.put(t.accountType);
                }
            }
        }
        String own = NAMES_ITS_ACCOUNT ? RawContacts.getLocalAccountType(phone) : null;
        return new JSONObject()
                .put("local_type", own == null ? JSONObject.NULL : own)
                .put("synced", synced)
                .put("copies", copies);
    }

    /** The photo in its full size; the small one when there is no other. */
    private static byte[] photo(ContentResolver cr, long id) {
        Uri raw = ContentUris.withAppendedId(RawContacts.CONTENT_URI, id);
        Uri full = Uri.withAppendedPath(raw, RawContacts.DisplayPhoto.CONTENT_DIRECTORY);
        try (AssetFileDescriptor f = cr.openAssetFileDescriptor(full, "r");
                InputStream in = f.createInputStream()) {
            return all(in, Integer.MAX_VALUE);
        } catch (IOException | RuntimeException none) {
            try (Cursor c = Rows.query(cr, Data.CONTENT_URI, new String[] {"data15"},
                    "raw_contact_id=" + id + " AND mimetype='" + Photo.CONTENT_ITEM_TYPE + "'",
                    null)) {
                return c.moveToFirst() ? c.getBlob(0) : null;
            }
        }
    }

    /** Everything; null when it is more than `most` bytes. */
    static byte[] all(InputStream in, int most) throws IOException {
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        byte[] buf = new byte[1 << 16];
        for (int n = in.read(buf); n >= 0; n = in.read(buf)) {
            if (out.size() + n > most) {
                return null;
            }
            out.write(buf, 0, n);
        }
        return out.toByteArray();
    }

    static void importAll(Phone phone, Wire wire) throws Exception {
        ContentResolver cr = phone.getContentResolver();
        JSONObject first = wire.read();
        ContentValues account = new ContentValues();
        // Without these two columns Android 16 picks the phone's default account.
        if (first != null && first.getString("account").equals("phone")) {
            boolean named = NAMES_ITS_ACCOUNT;
            account.put("account_name", named ? RawContacts.getLocalAccountName(phone) : null);
            account.put("account_type", named ? RawContacts.getLocalAccountType(phone) : null);
        }
        Map<String, Long> groups = new HashMap<>();
        for (JSONObject o = wire.read(); o != null; o = wire.read()) {
            byte[] photo = o.has("bytes") ? wire.readBytes(o.getInt("bytes")) : null;
            try {
                boolean whole = write(cr, account, o, photo, groups);
                wire.wrote(1);
                if (!whole) {
                    wire.withoutPhoto();
                }
            } catch (Exception e) {
                wire.failed(e);
            }
        }
        wire.endImport();
    }

    /** A contact without its photo is better than none. Returns whether the photo is there, too. */
    private static boolean write(ContentResolver cr, ContentValues account, JSONObject o,
            byte[] photo, Map<String, Long> groups) throws Exception {
        byte[] small = photo == null || photo.length <= LARGEST_PHOTO ? photo : smaller(cr, photo);
        try {
            writeAtOnce(cr, account, o, small, groups);
        } catch (TransactionTooLargeException e) {
            if (small == null) {
                throw e;
            }
            small = null;
            writeAtOnce(cr, account, o, null, groups);
        }
        return photo == null || small != null;
    }

    /**
     * The photo as Android itself would keep it: no side longer than this phone stores. null: it
     * is no picture. (Android can also take a photo of any size later, for a contact that is there
     * already. But it does that in the background and does not say how it went, and a phone lost in
     * between would keep a contact without its photo.)
     */
    private static byte[] smaller(ContentResolver cr, byte[] photo) {
        int most = 720;
        try (Cursor c = cr.query(ContactsContract.DisplayPhoto.CONTENT_MAX_DIMENSIONS_URI,
                new String[] {ContactsContract.DisplayPhoto.DISPLAY_MAX_DIM}, null, null, null)) {
            if (c != null && c.moveToFirst() && c.getInt(0) > 0) {
                most = c.getInt(0);
            }
        }
        BitmapFactory.Options o = new BitmapFactory.Options();
        o.inJustDecodeBounds = true;
        BitmapFactory.decodeByteArray(photo, 0, photo.length, o);
        o.inSampleSize = Math.max(1, Math.max(o.outWidth, o.outHeight) / most);
        o.inJustDecodeBounds = false;
        Bitmap b = BitmapFactory.decodeByteArray(photo, 0, photo.length, o);
        if (b == null) {
            return null;
        }
        float scale = most / (float) Math.max(b.getWidth(), b.getHeight());
        if (scale < 1) {
            b = Bitmap.createScaledBitmap(b, Math.max(1, Math.round(b.getWidth() * scale)),
                    Math.max(1, Math.round(b.getHeight() * scale)), true);
        }
        for (int quality = 95; quality > 30; quality -= 20) {
            ByteArrayOutputStream out = new ByteArrayOutputStream();
            if (b.compress(Bitmap.CompressFormat.JPEG, quality, out) && out.size() <= LARGEST_PHOTO) {
                return out.toByteArray();
            }
        }
        return null;
    }

    private static void writeAtOnce(ContentResolver cr, ContentValues account, JSONObject o,
            byte[] photo, Map<String, Long> groups) throws Exception {
        ArrayList<ContentProviderOperation> ops = new ArrayList<>();
        ContentValues raw = new ContentValues(account);
        raw.put("starred", o.optInt("starred"));
        ops.add(ContentProviderOperation.newInsert(RawContacts.CONTENT_URI).withValues(raw).build());
        JSONArray data = o.getJSONArray("data");
        for (int i = 0; i < data.length(); i++) {
            ops.add(row(Rows.values(data.getJSONObject(i), null)));
        }
        JSONArray in = o.getJSONArray("groups");
        for (int i = 0; i < in.length(); i++) {
            ContentValues v = new ContentValues();
            v.put("mimetype", GroupMembership.CONTENT_ITEM_TYPE);
            v.put(GroupMembership.GROUP_ROW_ID, group(cr, account, in.getString(i), groups));
            ops.add(row(v));
        }
        if (photo != null) {
            ContentValues v = new ContentValues();
            v.put("mimetype", Photo.CONTENT_ITEM_TYPE);
            v.put(Photo.PHOTO, photo); // Android makes the full and the small size from it
            ops.add(row(v));
        }
        cr.applyBatch(ContactsContract.AUTHORITY, ops);
    }

    private static ContentProviderOperation row(ContentValues v) {
        return ContentProviderOperation.newInsert(Data.CONTENT_URI)
                .withValues(v).withValueBackReference(Data.RAW_CONTACT_ID, 0).build();
    }

    /** The account that a contact written with `account` gets; null: the phone alone. */
    private static Account home(ContentResolver cr, ContentValues account) {
        if (!account.containsKey("account_type") && Build.VERSION.SDK_INT >= 36) {
            return RawContacts.DefaultAccount.getDefaultAccountForNewContacts(cr).getAccount();
        }
        String type = account.getAsString("account_type");
        return type == null ? null : new Account(account.getAsString("account_name"), type);
    }

    /** The group with this title in the same account; made when it is not there. */
    private static long group(ContentResolver cr, ContentValues account, String title,
            Map<String, Long> known) {
        Long id = known.get(title);
        if (id != null) {
            return id;
        }
        Account home = home(cr, account);
        String where = "deleted=0 AND title=? AND "
                + (home == null ? "account_type IS NULL" : "account_type=? AND account_name=?");
        String[] args = home == null ? new String[] {title}
                : new String[] {title, home.type, home.name};
        try (Cursor c = cr.query(Groups.CONTENT_URI, new String[] {"_id"}, where, args, null)) {
            if (c != null && c.moveToFirst()) {
                id = c.getLong(0);
            }
        }
        if (id == null) {
            ContentValues v = new ContentValues(account);
            v.put("title", title);
            v.put("group_visible", 1);
            id = ContentUris.parseId(cr.insert(Groups.CONTENT_URI, v));
        }
        known.put(title, id);
        return id;
    }
}
