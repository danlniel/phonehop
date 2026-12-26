package org.phonehop.helper;

import android.os.Build;
import android.os.IBinder;
import android.telephony.SubscriptionInfo;
import java.util.Collections;
import java.util.List;
import org.json.JSONException;
import org.json.JSONObject;

/** The SIMs that the phone knows, also those that are not in it any more: messages name them. */
final class Sims {
    private Sims() {}

    /** One line for each, with the names that Android's own table has; null: it does not say. */
    static void export(Wire wire) throws Exception {
        List<?> all = null;
        try {
            all = all();
        } catch (ReflectiveOperationException | RuntimeException e) {
            System.err.println("SIMs: " + Main.reason(e)); // nothing else is lost
        }
        if (all == null) {
            wire.line(new JSONObject().put("sim", JSONObject.NULL));
            return;
        }
        for (Object sim : all) {
            wire.line(new JSONObject().put("sim", json((SubscriptionInfo) sim)));
        }
    }

    /**
     * The table itself is closed to adb's shell from Android 11 on. The service is open to it. It
     * is asked directly, because SubscriptionManager needs more of an app than there is here.
     */
    private static List<?> all() throws ReflectiveOperationException {
        IBinder service = (IBinder) Class.forName("android.os.ServiceManager")
                .getMethod("getService", String.class).invoke(null, "isub");
        if (service == null) {
            return Collections.emptyList(); // a tablet without a modem
        }
        Object subs = Class.forName("com.android.internal.telephony.ISub$Stub")
                .getMethod("asInterface", IBinder.class).invoke(null, service);
        Class<?> type = Class.forName("com.android.internal.telephony.ISub");
        if (Build.VERSION.SDK_INT >= 30) {
            return (List<?>) type.getMethod("getAllSubInfoList", String.class, String.class)
                    .invoke(subs, Phone.SHELL, null);
        }
        return (List<?>) type.getMethod("getAllSubInfoList", String.class)
                .invoke(subs, Phone.SHELL);
    }

    private static JSONObject json(SubscriptionInfo sim) throws JSONException {
        CharSequence name = sim.getDisplayName();
        return new JSONObject()
                .put("_id", sim.getSubscriptionId())
                .put("icc_id", sim.getIccId())
                .put("sim_id", sim.getSimSlotIndex())
                .put("display_name", name == null ? null : name.toString())
                .put("carrier_name", sim.getCarrierName() == null ? null : sim.getCarrierName().toString())
                .put("number", sim.getNumber())
                .put("mcc", sim.getMccString())
                .put("mnc", sim.getMncString());
    }
}
