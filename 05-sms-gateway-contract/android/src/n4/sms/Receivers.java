package n4.sms;

import android.app.Activity;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.provider.Telephony;
import android.telephony.SmsManager;
import android.telephony.SmsMessage;

/** Holder for the three receivers (each is its own manifest component). */
public final class Receivers {
    private Receivers() {}

    static void startService(Context c) {
        try { c.startForegroundService(new Intent(c, SmsService.class)); } catch (Throwable ignored) { }
    }

    /** SMS_RECEIVED (not SMS_DELIVER: n4.sms is never the default SMS app). Exempt from implicit-broadcast limits. */
    public static final class Inbound extends BroadcastReceiver {
        @Override public void onReceive(Context c, Intent i) {
            if (i == null || !Telephony.Sms.Intents.SMS_RECEIVED_ACTION.equals(i.getAction())) return;
            SmsMessage[] msgs = Telephony.Sms.Intents.getMessagesFromIntent(i);
            if (msgs == null || msgs.length == 0) return;
            StringBuilder body = new StringBuilder();
            for (SmsMessage m : msgs) if (m != null && m.getMessageBody() != null) body.append(m.getMessageBody());
            String addr = msgs[0].getOriginatingAddress();
            long smsc = msgs[0].getTimestampMillis();
            int sub = i.getIntExtra("subscription", i.getIntExtra("android.telephony.extra.SUBSCRIPTION_INDEX", -1));
            Store s = Store.get(c);
            String b = body.toString();
            String eid = Store.hmac(Store.unhex(s.meta("device_key")), sub + "|" + addr + "|" + smsc + "|" + b);
            String rk = s.fileSecret("refkey");
            String ref = "hmac:" + Store.hmac(rk != null ? Store.unhex(rk) : Store.unhex(s.meta("device_key")),
                    addr == null ? "" : addr);
            boolean sens = Sensitive.isSensitive(b, addr);
            s.insertEvent(eid, smsc, ref, Sensitive.senderKind(addr), msgs.length, sens, sub, b, addr);
            startService(c);
        }
    }

    /** sentIntent / deliveryIntent, explicit + not exported. data = n4sms://op/<op_id> */
    public static final class Result extends BroadcastReceiver {
        @Override public void onReceive(Context c, Intent i) {
            if (i == null || i.getData() == null) return;
            String op = i.getData().getLastPathSegment();
            Store s = Store.get(c);
            if ("n4.sms.SENT".equals(i.getAction())) {
                int rc = getResultCode();
                if (rc == Activity.RESULT_OK) s.transition(op, "sent", null);
                else s.transition(op, "failed", sentError(rc));
            } else if ("n4.sms.DELIVERED".equals(i.getAction())) {
                byte[] pdu = i.getByteArrayExtra("pdu");
                String fmt = i.getStringExtra("format");
                if (pdu == null) return;
                SmsMessage m = SmsMessage.createFromPdu(pdu, fmt);
                if (m == null) return;
                int st = m.getStatus();
                if ("3gpp2".equals(fmt)) {
                    int cls = (st >> 24) & 0x03;  // ERROR_NONE=0, TEMPORARY=2, PERMANENT=3
                    if (cls == 0) s.transition(op, "delivered", null);
                    else if (cls == 3) s.transition(op, "delivery_failed", "status_" + st);
                } else {
                    if (st < 0x20) s.transition(op, "delivered", null);
                    else if (st >= 0x40) s.transition(op, "delivery_failed", "status_" + st);
                    // 0x20..0x3f: SC still trying; wait for the next report
                }
            }
        }

        static String sentError(int rc) {
            switch (rc) {
                case SmsManager.RESULT_ERROR_GENERIC_FAILURE: return "generic_failure";
                case SmsManager.RESULT_ERROR_RADIO_OFF: return "radio_off";
                case SmsManager.RESULT_ERROR_NULL_PDU: return "null_pdu";
                case SmsManager.RESULT_ERROR_NO_SERVICE: return "no_service";
                case SmsManager.RESULT_ERROR_LIMIT_EXCEEDED: return "limit_exceeded";
                default: return "error_" + rc;
            }
        }
    }

    public static final class Boot extends BroadcastReceiver {
        @Override public void onReceive(Context c, Intent i) {
            if (i != null && Intent.ACTION_BOOT_COMPLETED.equals(i.getAction())) startService(c);
        }
    }
}
