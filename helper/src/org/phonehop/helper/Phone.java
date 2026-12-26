package org.phonehop.helper;

import android.content.AttributionSource;
import android.content.ContentResolver;
import android.content.Context;
import android.content.ContextWrapper;
import android.content.IContentProvider;
import android.os.Binder;
import android.os.Build;
import android.os.IBinder;
import android.os.Looper;
import java.lang.reflect.Constructor;
import java.lang.reflect.Field;
import java.util.HashMap;
import java.util.Map;

/**
 * A Context that speaks for com.android.shell, and a ContentResolver that asks the activity
 * manager for a provider, as `content` does.
 *
 * <p>Adapted from scrcpy (https://github.com/Genymobile/scrcpy), Copyright (C) 2018 Genymobile,
 * Copyright (C) 2018-2026 Romain Vimont, Apache License 2.0.
 */
final class Phone extends ContextWrapper {
    private static final String SHELL = "com.android.shell";
    private static final int SHELL_UID = 2000;
    private final ContentResolver resolver;

    private Phone(Context system) {
        super(system);
        resolver = new Resolver(this);
    }

    static Phone open() throws Exception {
        Looper.prepareMainLooper();
        Class<?> threads = Class.forName("android.app.ActivityThread");
        Constructor<?> make = threads.getDeclaredConstructor();
        make.setAccessible(true);
        Object thread = make.newInstance();
        set(threads, null, "sCurrentActivityThread", thread);
        set(threads, thread, "mSystemThread", true);
        if (Build.VERSION.SDK_INT >= 31) {
            Class<?> controllers = Class.forName("android.app.ConfigurationController");
            Constructor<?> controller = controllers.getDeclaredConstructor(
                    Class.forName("android.app.ActivityThreadInternal"));
            controller.setAccessible(true);
            set(threads, thread, "mConfigurationController", controller.newInstance(thread));
        }
        return new Phone((Context) threads.getDeclaredMethod("getSystemContext").invoke(thread));
    }

    private static void set(Class<?> c, Object of, String field, Object value) throws Exception {
        Field f = c.getDeclaredField(field);
        f.setAccessible(true);
        f.set(of, value);
    }

    @Override public String getPackageName() {
        return SHELL;
    }

    @Override public String getOpPackageName() {
        return SHELL;
    }

    @Override public AttributionSource getAttributionSource() {
        return new AttributionSource.Builder(SHELL_UID).setPackageName(SHELL).build();
    }

    @Override public Context getApplicationContext() {
        return this;
    }

    @Override public ContentResolver getContentResolver() {
        return resolver;
    }

    /** The methods without @Override are hidden ones; the phone finds them by their names. */
    private static final class Resolver extends ContentResolver {
        private final IBinder token = new Binder();
        private final Map<String, IContentProvider> open = new HashMap<>();

        Resolver(Context c) {
            super(c);
        }

        protected IContentProvider acquireProvider(Context c, String name) {
            return open.computeIfAbsent(name, this::ask);
        }

        protected IContentProvider acquireUnstableProvider(Context c, String name) {
            return acquireProvider(c, name);
        }

        public boolean releaseProvider(IContentProvider p) {
            return true;
        }

        public boolean releaseUnstableProvider(IContentProvider p) {
            return true;
        }

        public void unstableProviderDied(IContentProvider p) {
            open.values().remove(p);
        }

        private IContentProvider ask(String name) {
            try {
                Object am = Class.forName("android.app.ActivityManagerNative")
                        .getDeclaredMethod("getDefault").invoke(null);
                Object holder;
                try {
                    holder = am.getClass()
                            .getMethod("getContentProviderExternal",
                                    String.class, int.class, IBinder.class, String.class)
                            .invoke(am, name, 0, token, "phonehop");
                } catch (NoSuchMethodException android9) {
                    holder = am.getClass()
                            .getMethod("getContentProviderExternal",
                                    String.class, int.class, IBinder.class)
                            .invoke(am, name, 0, token);
                }
                if (holder == null) {
                    throw new IllegalStateException("this phone has no provider " + name);
                }
                Field provider = holder.getClass().getDeclaredField("provider");
                provider.setAccessible(true);
                return (IContentProvider) provider.get(holder);
            } catch (ReflectiveOperationException e) {
                throw new IllegalStateException(e);
            }
        }
    }
}
