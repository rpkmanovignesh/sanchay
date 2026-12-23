/* Sanchay — Firebase project wiring for project "sanchay-007".
 *
 * The Firebase web config below is public client-side configuration, not a
 * secret: access is enforced by Firebase Security Rules and API-key HTTP
 * referrer restrictions. Keeping it in one file means every web surface
 * (landing page, brand desk, retailer desk and customer app) reports to the
 * same Firebase project.
 *
 * The modular Firebase JS SDK is loaded from the pinned gstatic version below.
 * The Content-Security-Policy in src/routes/mod.rs allowlists exactly the
 * origins Firebase and Google Analytics need, and still forbids inline scripts.
 * Environments where Analytics is unsupported (for example, browsers without
 * IndexedDB or with cookies disabled) simply continue without Analytics.
 */
import { initializeApp } from "https://www.gstatic.com/firebasejs/13.5.1/firebase-app.js";
import {
  getAnalytics,
  isSupported,
} from "https://www.gstatic.com/firebasejs/13.5.1/firebase-analytics.js";

export const firebaseConfig = {
  apiKey: "AIzaSyDkhTHw2FKz0CiHgjqwTBeswl-9SmpjGus",
  authDomain: "sanchay-007.firebaseapp.com",
  projectId: "sanchay-007",
  storageBucket: "sanchay-007.firebasestorage.app",
  messagingSenderId: "753109685658",
  appId: "1:753109685658:web:e8018c3c408cee6a605623",
  measurementId: "G-Z5MCS67Q8N",
};

const app = initializeApp(firebaseConfig);
const firebase = { app, analytics: null };

window.sanchayFirebase = firebase;

try {
  if (await isSupported()) {
    firebase.analytics = getAnalytics(app);
    window.dispatchEvent(
      new CustomEvent("sanchay:firebase-ready", { detail: firebase }),
    );
  }
} catch (error) {
  console.warn("[firebase] Analytics not started:", error);
}
