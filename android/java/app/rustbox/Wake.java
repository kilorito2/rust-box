package app.rustbox;

import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;

/** After turning the phone on or updating the app. {@link App} has already set everything going. */
public final class Wake extends BroadcastReceiver {
    @Override
    public void onReceive(Context c, Intent intent) {}
}
